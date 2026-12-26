//! The expression language of the DDI files (`Col1,Col2=>expression`).
//!
//! The dependent columns are the lambda parameters, typed `string`: a bare column name is its own name.
//!
//! exmail interprets the same text over a closed set of functions (section 4 of `analysis/101-ecp-ddi-trace.md`, counted over all
//! the 165 original files). A function outside the set is [`ExprError::Unsupported`]: the workflow answers a fault, it is never
//! guessed. Input is bounded: expression length, nesting depth, string size.

use super::value::{MAX_STRING, Row, V};

const MAX_LEN: usize = 8192;
const MAX_DEPTH: usize = 120;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ExprError {
    #[error("The expression '{0}' is not valid: {1}")]
    Parse(String, String),
    #[error("The function '{0}' is not supported by this server")]
    Unsupported(String),
    #[error("{0}")]
    Eval(String),
    /// A `FaultException` the helper functions throw (`StringExtension.FaultIfNullOrEmpty`): the message goes to the client as it is.
    #[error("{0}")]
    Fault(String),
}

/// What an expression may ask of its environment.
pub trait ExprHost {
    /// `DDIUtil.IsInRole`.
    fn is_in_role(&self, role: &str) -> bool;
    /// `Strings.<Name>`: the localized string of the control panel (slice 5); `None` if the table has no such name.
    fn string(&self, name: &str) -> Option<String>;
    /// `DDIUtil.EnumToLocalizedString`: the display text of an enum value; the raw name when the table does not know it.
    fn enum_text(&self, value: &str) -> String;
    /// `DirectoryStrings.<Name>` of `Microsoft.Exchange.Data.Directory.dll` (the texts of `LocDescription` enums); `None` without the library.
    fn directory_string(&self, _name: &str) -> Option<String> {
        None
    }
    /// `Identity.FromExecutingUserId`.
    fn executing_user(&self) -> (String, String);
    /// `DDIHelper.GetListDefaultResultSize` (`GetListDefaultResultSize` app setting, 500).
    fn list_default_size(&self) -> i64 {
        500
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Ast {
    Lit(V),
    /// `@0[col]` / `@1[col]` (index 0 or 1 and the column expression).
    Cell(u8, Box<Ast>),
    /// A bare identifier: a lambda parameter (its own name) or the head of a dotted name.
    Name(String),
    Member(Box<Ast>, String),
    Call(Box<Ast>, Vec<Ast>),
    Index(Box<Ast>, Box<Ast>),
    Not(Box<Ast>),
    Neg(Box<Ast>),
    Bin(Op, Box<Ast>, Box<Ast>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

/// A parsed `Cols=>body`.
#[derive(Debug, Clone)]
pub struct Compiled {
    /// `ColumnExpression.DependentColumns`.
    pub dependent: Vec<String>,
    body: Ast,
    src: String,
}

/// `ExpressionCalculator.BuildColumnExpression` + the Dynamic LINQ parse.
pub fn compile(text: &str) -> Result<Compiled, ExprError> {
    if text.len() > MAX_LEN {
        return Err(ExprError::Parse(text.chars().take(40).collect(), "too long".into()));
    }
    let parts: Vec<&str> = text.split("=>").collect();
    if parts.len() < 2 {
        return Err(ExprError::Parse(text.to_owned(), "no '=>'".into()));
    }
    let dependent: Vec<String> = parts[0].split(',').map(|s| s.trim().to_owned()).collect();
    let mut p = Parser { toks: lex(parts[1]).map_err(|e| ExprError::Parse(text.to_owned(), e))?, pos: 0, depth: 0 };
    let body = p.expr().map_err(|e| ExprError::Parse(text.to_owned(), e))?;
    if p.pos != p.toks.len() {
        return Err(ExprError::Parse(text.to_owned(), "unexpected token".into()));
    }
    Ok(Compiled { dependent, body, src: text.to_owned() })
}

/// A helper method is invoked through reflection: its exception reaches the caller as a `TargetInvocationException`, whose message is
/// the one `LambdaExpressionException` shows (lab: a picker search text that is not JSON).
fn invoked(_: ExprError) -> ExprError {
    ExprError::Eval("Exception has been thrown by the target of an invocation.".into())
}

/// The evaluation environment: `@0` is `row` (null when the table has not exactly one row), `@1` is `input`.
pub struct Scope<'a> {
    pub row: Option<&'a Row>,
    pub input: &'a Row,
    pub host: &'a dyn ExprHost,
}

impl Compiled {
    pub fn eval(&self, scope: &Scope<'_>) -> Result<V, ExprError> {
        eval(&self.body, scope, &self.dependent, 0).map_err(|e| match e {
            ExprError::Eval(m) => ExprError::Eval(format!("\r\nSystem throws an exception at calculating Lambda Expression : [ {} ]\r\n{m}", self.src.split_once("=>").map_or(self.src.as_str(), |x| x.1))),
            e => e,
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Lexer

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(i64),
    Str(String),
    Id(String),
    At(u8),
    Sym(&'static str),
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let ch = c[i];
        match ch {
            ' ' | '\t' | '\r' | '\n' => i += 1,
            '"' => {
                let mut v = String::new();
                i += 1;
                loop {
                    match c.get(i) {
                        None => return Err("unterminated string".into()),
                        // Dynamic LINQ: a doubled quote is a quote.
                        Some('"') if c.get(i + 1) == Some(&'"') => {
                            v.push('"');
                            i += 2;
                        }
                        Some('"') => {
                            i += 1;
                            break;
                        }
                        Some(x) => {
                            v.push(*x);
                            i += 1;
                        }
                    }
                    if v.len() > MAX_STRING {
                        return Err("string too long".into());
                    }
                }
                out.push(Tok::Str(v));
            }
            '\'' => {
                // A single quoted string (Dynamic LINQ accepts both).
                let mut v = String::new();
                i += 1;
                loop {
                    match c.get(i) {
                        None => return Err("unterminated string".into()),
                        Some('\'') => {
                            i += 1;
                            break;
                        }
                        Some(x) => {
                            v.push(*x);
                            i += 1;
                        }
                    }
                }
                out.push(Tok::Str(v));
            }
            '0'..='9' => {
                let st = i;
                while i < c.len() && c[i].is_ascii_digit() {
                    i += 1;
                }
                let n: String = c[st..i].iter().collect();
                out.push(Tok::Num(n.parse().map_err(|_| "number out of range".to_string())?));
            }
            '@' => {
                let d = c.get(i + 1).and_then(|d| d.to_digit(10)).ok_or("expected @0 or @1")?;
                if d > 1 {
                    return Err("only @0 and @1 exist".into());
                }
                out.push(Tok::At(d as u8));
                i += 2;
            }
            c0 if c0.is_alphabetic() || c0 == '_' => {
                let st = i;
                while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                    i += 1;
                }
                out.push(Tok::Id(c[st..i].iter().collect()));
            }
            _ => {
                let two: String = c[i..(i + 2).min(c.len())].iter().collect();
                let sym = match two.as_str() {
                    "&&" => Some("&&"),
                    "||" => Some("||"),
                    "==" => Some("=="),
                    "!=" => Some("!="),
                    "<=" => Some("<="),
                    ">=" => Some(">="),
                    "<>" => Some("!="),
                    _ => None,
                };
                if let Some(s2) = sym {
                    out.push(Tok::Sym(s2));
                    i += 2;
                } else {
                    let s1 = match ch {
                        '=' => "==",
                        '(' => "(",
                        ')' => ")",
                        '[' => "[",
                        ']' => "]",
                        ',' => ",",
                        '.' => ".",
                        '!' => "!",
                        '<' => "<",
                        '>' => ">",
                        '+' => "+",
                        '-' => "-",
                        '*' => "*",
                        '/' => "/",
                        '%' => "%",
                        _ => return Err(format!("unexpected character '{ch}'")),
                    };
                    out.push(Tok::Sym(s1));
                    i += 1;
                }
            }
        }
        if out.len() > 4096 {
            return Err("too many tokens".into());
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------------------------
// Parser (precedence climbing)

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    fn eat(&mut self, s: &str) -> bool {
        if matches!(self.peek(), Some(Tok::Sym(x)) if *x == s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, s: &str) -> Result<(), String> {
        if self.eat(s) { Ok(()) } else { Err(format!("expected '{s}'")) }
    }
    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { Err("nesting too deep".into()) } else { Ok(()) }
    }

    fn expr(&mut self) -> Result<Ast, String> {
        self.binary(0)
    }

    fn binop(&self) -> Option<(Op, u8)> {
        let t = self.peek()?;
        let s = match t {
            Tok::Sym(s) => *s,
            Tok::Id(i) if i.eq_ignore_ascii_case("and") => "&&",
            Tok::Id(i) if i.eq_ignore_ascii_case("or") => "||",
            _ => return None,
        };
        Some(match s {
            "||" => (Op::Or, 1),
            "&&" => (Op::And, 2),
            "==" => (Op::Eq, 3),
            "!=" => (Op::Ne, 3),
            "<" => (Op::Lt, 4),
            "<=" => (Op::Le, 4),
            ">" => (Op::Gt, 4),
            ">=" => (Op::Ge, 4),
            "+" => (Op::Add, 5),
            "-" => (Op::Sub, 5),
            "*" => (Op::Mul, 6),
            "/" => (Op::Div, 6),
            "%" => (Op::Rem, 6),
            _ => return None,
        })
    }

    fn binary(&mut self, min: u8) -> Result<Ast, String> {
        self.enter()?;
        let mut lhs = self.unary()?;
        while let Some((op, prec)) = self.binop() {
            if prec < min.max(1) {
                break;
            }
            self.pos += 1;
            let rhs = self.binary(prec + 1)?;
            lhs = Ast::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        self.depth -= 1;
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Ast, String> {
        self.enter()?;
        let r = if self.eat("!") {
            Ast::Not(Box::new(self.unary()?))
        } else if matches!(self.peek(), Some(Tok::Id(i)) if i.eq_ignore_ascii_case("not")) {
            self.pos += 1;
            Ast::Not(Box::new(self.unary()?))
        } else if self.eat("-") {
            Ast::Neg(Box::new(self.unary()?))
        } else {
            self.postfix()?
        };
        self.depth -= 1;
        Ok(r)
    }

    fn postfix(&mut self) -> Result<Ast, String> {
        let mut e = self.primary()?;
        loop {
            if self.eat(".") {
                match self.toks.get(self.pos).cloned() {
                    Some(Tok::Id(n)) => {
                        self.pos += 1;
                        e = Ast::Member(Box::new(e), n);
                    }
                    _ => return Err("expected a member name".into()),
                }
            } else if self.eat("(") {
                let mut args = Vec::new();
                if !self.eat(")") {
                    loop {
                        args.push(self.expr()?);
                        if self.eat(",") {
                            continue;
                        }
                        self.expect(")")?;
                        break;
                    }
                }
                if args.len() > 32 {
                    return Err("too many arguments".into());
                }
                e = Ast::Call(Box::new(e), args);
            } else if self.eat("[") {
                let i = self.expr()?;
                self.expect("]")?;
                e = Ast::Index(Box::new(e), Box::new(i));
            } else {
                return Ok(e);
            }
        }
    }

    fn primary(&mut self) -> Result<Ast, String> {
        self.enter()?;
        let t = self.toks.get(self.pos).cloned().ok_or("unexpected end")?;
        self.pos += 1;
        let r = match t {
            Tok::Num(n) => Ast::Lit(V::Int(n)),
            Tok::Str(s) => Ast::Lit(V::Str(s)),
            Tok::At(i) => {
                self.expect("[")?;
                let col = self.expr()?;
                self.expect("]")?;
                Ast::Cell(i, Box::new(col))
            }
            Tok::Id(n) => match n.to_ascii_lowercase().as_str() {
                "true" => Ast::Lit(V::Bool(true)),
                "false" => Ast::Lit(V::Bool(false)),
                "null" => Ast::Lit(V::Null),
                _ => Ast::Name(n),
            },
            Tok::Sym("(") => {
                let e = self.expr()?;
                self.expect(")")?;
                e
            }
            Tok::Sym(s) => return Err(format!("unexpected '{s}'")),
        };
        self.depth -= 1;
        Ok(r)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Evaluator

fn err<T>(m: impl Into<String>) -> Result<T, ExprError> {
    Err(ExprError::Eval(m.into()))
}

/// A dotted name resolved to its parts, when the AST is `Name(.Member)*`.
fn dotted(a: &Ast) -> Option<Vec<String>> {
    match a {
        Ast::Name(n) => Some(vec![n.clone()]),
        Ast::Member(b, m) => {
            let mut v = dotted(b)?;
            v.push(m.clone());
            Some(v)
        }
        _ => None,
    }
}

fn eval(a: &Ast, s: &Scope<'_>, params: &[String], depth: usize) -> Result<V, ExprError> {
    if depth > MAX_DEPTH * 2 {
        return err("expression too deep");
    }
    let d = depth + 1;
    match a {
        Ast::Lit(v) => Ok(v.clone()),
        Ast::Cell(which, col) => {
            let c = eval(col, s, params, d)?.to_text();
            match which {
                0 => match s.row {
                    Some(r) => Ok(r.get(&c)),
                    None => err("the data row is not available"),
                },
                _ => Ok(s.input.get(&c)),
            }
        }
        Ast::Name(n) => {
            if params.iter().any(|p| p.eq_ignore_ascii_case(n)) {
                return Ok(V::Str(n.clone()));
            }
            // A bare predefined type name only means something as the head of a member or call.
            Err(ExprError::Unsupported(n.clone()))
        }
        Ast::Not(x) => match eval(x, s, params, d)? {
            V::Bool(b) => Ok(V::Bool(!b)),
            V::Null => err("'!' needs a boolean"),
            other => match other.as_bool() {
                Some(b) => Ok(V::Bool(!b)),
                None => err("'!' needs a boolean"),
            },
        },
        Ast::Neg(x) => match eval(x, s, params, d)? {
            V::Int(i) => Ok(V::Int(-i)),
            _ => err("'-' needs a number"),
        },
        Ast::Bin(op, l, r) => binary(*op, l, r, s, params, d),
        Ast::Index(b, i) => {
            let base = eval(b, s, params, d)?;
            let idx = eval(i, s, params, d)?;
            match (base, idx) {
                (V::List(l), V::Int(n)) => l.get(usize::try_from(n).unwrap_or(usize::MAX)).cloned().ok_or_else(|| ExprError::Eval("index out of range".into())),
                (V::Str(t), V::Int(n)) => t.chars().nth(usize::try_from(n).unwrap_or(usize::MAX)).map(|c| V::Str(c.to_string())).ok_or_else(|| ExprError::Eval("index out of range".into())),
                (V::Obj(o), V::Str(k)) => Ok(o.iter().find(|(n, _)| n.eq_ignore_ascii_case(&k)).map(|(_, v)| v.clone()).unwrap_or(V::Null)),
                _ => err("cannot index this value"),
            }
        }
        Ast::Member(b, name) => {
            if let Some(path) = dotted(a)
                && let Some(v) = static_member(&path, s)?
            {
                return Ok(v);
            }
            let base = eval(b, s, params, d)?;
            property(&base, name)
        }
        Ast::Call(f, args) => call(f, args, s, params, d),
    }
}

fn binary(op: Op, l: &Ast, r: &Ast, s: &Scope<'_>, p: &[String], d: usize) -> Result<V, ExprError> {
    match op {
        Op::And | Op::Or => {
            let lv = truth(&eval(l, s, p, d)?)?;
            // Short circuit, as `&&` and `||` of Dynamic LINQ (`Expression.AndAlso/OrElse`).
            if (op == Op::And && !lv) || (op == Op::Or && lv) {
                return Ok(V::Bool(lv));
            }
            Ok(V::Bool(truth(&eval(r, s, p, d)?)?))
        }
        _ => {
            let a = eval(l, s, p, d)?;
            let b = eval(r, s, p, d)?;
            match op {
                Op::Eq => Ok(V::Bool(equals(&a, &b))),
                Op::Ne => Ok(V::Bool(!equals(&a, &b))),
                Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                    let ord = compare(&a, &b)?;
                    Ok(V::Bool(match op {
                        Op::Lt => ord.is_lt(),
                        Op::Le => ord.is_le(),
                        Op::Gt => ord.is_gt(),
                        _ => ord.is_ge(),
                    }))
                }
                Op::Add => match (&a, &b) {
                    (V::Int(x), V::Int(y)) => x.checked_add(*y).map(V::Int).ok_or_else(|| ExprError::Eval("overflow".into())),
                    (V::Str(_), _) | (_, V::Str(_)) => {
                        let t = format!("{}{}", a.to_text(), b.to_text());
                        if t.len() > MAX_STRING { err("string too long") } else { Ok(V::Str(t)) }
                    }
                    _ => err("'+' needs numbers or strings"),
                },
                Op::Sub | Op::Mul | Op::Div | Op::Rem => match (&a, &b) {
                    (V::Int(x), V::Int(y)) => match op {
                        Op::Sub => x.checked_sub(*y),
                        Op::Mul => x.checked_mul(*y),
                        Op::Div => x.checked_div(*y),
                        _ => x.checked_rem(*y),
                    }
                    .map(V::Int)
                    .ok_or_else(|| ExprError::Eval("arithmetic error".into())),
                    _ => err("arithmetic needs numbers"),
                },
                Op::And | Op::Or => unreachable!(),
            }
        }
    }
}

fn truth(v: &V) -> Result<bool, ExprError> {
    v.as_bool().ok_or_else(|| ExprError::Eval("a boolean was expected".into()))
}

fn equals(a: &V, b: &V) -> bool {
    match (a, b) {
        (V::Str(x), V::Str(y)) => x == y,
        (V::Id { raw: x, .. }, V::Id { raw: y, .. }) => x.eq_ignore_ascii_case(y),
        _ => a == b,
    }
}

fn compare(a: &V, b: &V) -> Result<std::cmp::Ordering, ExprError> {
    match (a, b) {
        (V::Int(x), V::Int(y)) => Ok(x.cmp(y)),
        (V::Str(x), V::Str(y)) => Ok(culture_cmp(x, y)),
        (V::Bool(x), V::Bool(y)) => Ok(x.cmp(y)),
        _ => err("these values cannot be compared"),
    }
}

/// An approximation of the invariant-culture string comparison `string.Compare`/`OrderBy` use: letters compare case-insensitively first,
/// lower case sorts before upper case on a tie. The control panel server is localized, the engine is not: en-US only.
pub fn culture_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let key = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<String>();
    key(a).cmp(&key(b)).then_with(|| {
        // lower case before upper case at the first difference
        for (x, y) in a.chars().zip(b.chars()) {
            if x != y {
                return if x.is_lowercase() { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
            }
        }
        a.len().cmp(&b.len())
    })
}

fn property(v: &V, name: &str) -> Result<V, ExprError> {
    match (v, name.to_ascii_lowercase().as_str()) {
        (V::Id { raw, .. }, "rawidentity") => Ok(V::Str(raw.clone())),
        (V::Id { display, .. }, "displayname") => Ok(V::Str(display.clone())),
        (V::Str(s), "length") => Ok(V::Int(s.chars().count() as i64)),
        // `DateTime.Ticks` of a date as the cmdlets write it (100 ns since 0001-01-01).
        (V::Str(s), "ticks") => chrono::NaiveDateTime::parse_from_str(s, "%m/%d/%Y %I:%M:%S %p")
            .map(|d| V::Int((d.and_utc().timestamp() + 62_135_596_800).saturating_mul(10_000_000)))
            .map_err(|_| ExprError::Eval("the value is not a date".into())),
        (V::List(l), "length" | "count") => Ok(V::Int(l.len() as i64)),
        (V::Obj(o), _) => Ok(o.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).unwrap_or(V::Null)),
        _ => Err(ExprError::Unsupported(format!(".{name}"))),
    }
}

/// `Type.Member` constants and properties of the predefined types.
fn static_member(path: &[String], s: &Scope<'_>) -> Result<Option<V>, ExprError> {
    let lc: Vec<String> = path.iter().map(|p| p.to_ascii_lowercase()).collect();
    let l: Vec<&str> = lc.iter().map(String::as_str).collect();
    Ok(match l.as_slice() {
        ["int32", "maxvalue"] => Some(V::Int(i64::from(i32::MAX))),
        ["int32", "minvalue"] => Some(V::Int(i64::from(i32::MIN))),
        ["dbnull", "value"] => Some(V::Null),
        ["rtlutil", "isrtl"] => Some(V::Bool(false)),
        ["mastertype", _] => Some(V::Str(path[1].clone())),
        ["string", "empty"] => Some(V::Str(String::new())),
        ["ddihelper", "getlistdefaultresultsize"] => Some(V::Int(s.host.list_default_size())),
        ["ddihelper", "getlistasyncmoderesultsize"] => Some(V::Int(20000)),
        ["ddihelper", "isgetlistasync"] | ["ddihelper", "isgetlistpreload"] => Some(V::Bool(false)),
        // `MailboxPropertiesHelper` statics (on premises values) and `ExportCsvHandler` (no export from this server).
        ["mailboxpropertieshelper", "getlistpropertyset"] => Some(V::Str("PrimarySmtpAddress,DisplayName,RecipientTypeDetails,ArchiveGuid,Identity".into())),
        ["mailboxpropertieshelper", "consolesmallset"] => Some(V::Str("DisplayName,Alias,OrganizationalUnit,PrimarySmtpAddress,EmailAddresses,HiddenFromAddressListsEnabled,Name,WhenChanged,City,Company,CountryOrRegion,DatabaseName,Department,ExpansionServer,ExternalEmailAddress,FirstName,LastName,Office,StateOrProvince,Title,UMEnabled,HasActiveSyncDevicePartnership,Manager,SharingPolicy,ArchiveGuid,IsValidSecurityPrincipal,ArchiveState,MailboxMoveTargetMDB,MailboxMoveSourceMDB,MailboxMoveFlags,MailboxMoveRemoteHostName,MailboxMoveBatchName,MailboxMoveStatus,RecipientType,RecipientTypeDetails,Identity,ExchangeVersion,OrganizationId".into())),
        ["exportcsvhandler", "isexportcsv"] => Some(V::Bool(false)),
        ["exportcsvhandler", "getlistexportcsvdefaultresultsize"] => Some(V::Int(i64::from(i32::MAX))),
        // Enum members compare by name (the values from the cmdlets are names).
        ["recipienttypedetails", m] | ["archivestate", m] | ["deviceaccessstatereason", m] => { let _ = m; Some(V::Str(path[1].clone())) },
        ["strings", name] => {
            let _ = name;
            let n = &path[1];
            Some(V::Str(s.host.string(n).ok_or_else(|| ExprError::Eval(format!("the string 'Strings.{n}' is not in the string table")))?))
        }
        _ => None,
    })
}

fn call(f: &Ast, args: &[Ast], s: &Scope<'_>, p: &[String], d: usize) -> Result<V, ExprError> {
    // Static functions are written as a dotted name or a bare name.
    if let Some(path) = dotted(f) {
        let lc: Vec<String> = path.iter().map(|x| x.to_ascii_lowercase()).collect();
        let l: Vec<&str> = lc.iter().map(String::as_str).collect();
        let ev = |i: usize| -> Result<V, ExprError> { args.get(i).map_or(Ok(V::Null), |a| eval(a, s, p, d)) };
        let need = |n: usize| -> Result<(), ExprError> { if args.len() == n { Ok(()) } else { err(format!("{} takes {n} argument(s)", path.join("."))) } };
        match l.as_slice() {
            ["iif"] => {
                need(3)?;
                let c = truth(&ev(0)?)?;
                return eval(&args[if c { 1 } else { 2 }], s, p, d);
            }
            ["boolean"] | ["bool"] | ["convert", "toboolean"] => {
                need(1)?;
                return Ok(V::Bool(match ev(0)? {
                    V::Null => false,
                    V::Int(i) => i != 0,
                    v => v.as_bool().ok_or_else(|| ExprError::Eval("the value is not a boolean".into()))?,
                }));
            }
            ["connectmailboxservice", "getmatcheduserfilter"] => {
                need(2)?;
                let (name, dn) = (ev(0)?.to_text(), ev(1)?.to_text());
                let cn = dn.to_ascii_uppercase().rfind("/CN=").map(|i| dn[i + 4..].to_owned()).unwrap_or_default();
                let parts: Vec<String> = [name, cn]
                    .iter()
                    .filter(|t| !t.is_empty())
                    .map(|t| format!("DisplayName -eq '{0}' -or SamAccountName -eq '{0}'", t.replace('\'', "''")))
                    .collect();
                if parts.is_empty() {
                    return err("argument disp or legDN can not be both null");
                }
                return Ok(V::Str(format!("({}) -and (RecipientTypeDetails -eq 'User' -or RecipientTypeDetails -eq 'DisabledUser')", parts.join(" -or "))));
            }
            // the cast `DateTime(value)`: the value is a date already, in the text the cmdlet wrote
            ["datetime"] => {
                need(1)?;
                return ev(0);
            }
            ["string"] | ["convert", "tostring"] => {
                need(1)?;
                return Ok(V::Str(ev(0)?.to_text()));
            }
            ["int32"] | ["int"] | ["toint"] | ["toint32"] | ["convert", "toint32"] | ["int32", "parse"] => {
                need(1)?;
                return match ev(0)? {
                    V::Int(i) => Ok(V::Int(i)),
                    V::Str(t) => t.trim().parse::<i32>().map(|i| V::Int(i64::from(i))).map_err(|_| ExprError::Eval("input string was not in a correct format".into())),
                    V::Bool(b) => Ok(V::Int(i64::from(b))),
                    _ => err("cannot convert the value to a number"),
                };
            }
            ["string", "format"] => {
                let fmt = ev(0)?.to_text();
                let vals: Vec<V> = (1..args.len()).map(ev).collect::<Result<_, _>>()?;
                return format_composite(&fmt, &vals).map(V::Str);
            }
            ["string", "compare"] | ["string", "equals"] => {
                let (a, b) = (ev(0)?.to_text(), ev(1)?.to_text());
                let ignore = args.len() > 2 && matches!(ev(2)?, V::Bool(true));
                if l[1] == "equals" {
                    return Ok(V::Bool(if ignore { a.eq_ignore_ascii_case(&b) } else { a == b }));
                }
                let o = if ignore { culture_cmp(&a.to_lowercase(), &b.to_lowercase()) } else { culture_cmp(&a, &b) };
                return Ok(V::Int(o as i64));
            }
            ["ddihelper", "isemptyvalue"] => {
                need(1)?;
                return Ok(V::Bool(ev(0)?.is_empty_value()));
            }
            // The raw identities of a non-empty array under `add` / `remove`.
            ["ddihelper", f @ ("converttoaddhashtable" | "converttoremovehashtable")] => {
                need(1)?;
                let key = if *f == "converttoaddhashtable" { super::value::HASH_ADD } else { super::value::HASH_REMOVE };
                let items = match ev(0)? {
                    V::Null => return Ok(V::Obj(Vec::new())),
                    V::List(l) if !l.is_empty() && l.iter().all(|x| matches!(x, V::Id { .. })) => l,
                    v @ V::Id { .. } => vec![v],
                    _ => return Err(ExprError::Fault("Expected object array of Microsoft.Exchange.Management.ControlPanel.Identity to be converted into Hashtable for add or remove bulk operation".into())),
                };
                let raw = items.into_iter().map(|x| V::Str(x.to_text())).collect::<Vec<_>>();
                return Ok(V::Obj(vec![(key.to_owned(), V::List(raw))]));
            }
            ["ddihelper", "asteriskaround"] => {
                need(1)?;
                let t = ev(0)?.to_text();
                return Ok(V::Str(if t.is_empty() { "*".into() } else { format!("*{t}*") }));
            }
            ["ddihelper", "isffo"] => return Ok(V::Bool(false)),
            ["publicfoldersservice", "currentpath", "tostring"] => return Ok(V::Str(super::workflow::publicfolder::current_path())),
            ["ddiutil", "isinrole"] => {
                need(1)?;
                return Ok(V::Bool(s.host.is_in_role(&ev(0)?.to_text())));
            }
            ["ddiutil", "enumtolocalizedstring"] | ["ddiutil", "enumtolocalizedstringforowaoption"] => {
                need(1)?;
                return Ok(match ev(0)? {
                    V::Null => V::Null,
                    v => V::Str(s.host.enum_text(&v.to_text())),
                });
            }
            ["ddiutil", "join"] => {
                need(2)?;
                let sep = ev(0)?.to_text();
                return Ok(V::Str(match ev(1)? {
                    V::List(items) => items.iter().map(V::to_text).collect::<Vec<_>>().join(&sep),
                    V::Null => String::new(),
                    v => v.to_text(),
                }));
            }
            // Nothing for no time. The only times these pages show are the log
            // times of a database copy, which this server does not have.
            ["ddiutil", "nullabledatetimetouserstring"] => {
                need(1)?;
                if ev(0)?.is_empty_value() {
                    return Ok(V::Null);
                }
                return Err(ExprError::Unsupported("DDIUtil.NullableDateTimeToUserString of a time".into()));
            }
            ["ddiutil", "length"] => {
                need(1)?;
                return Ok(V::Int(match ev(0)? {
                    V::List(l) => l.len() as i64,
                    V::Null => 0,
                    v => v.to_text().chars().count() as i64,
                }));
            }
            ["ddiutil", "adobjectidstonames"] => {
                need(1)?;
                return Ok(match ev(0)? {
                    V::List(items) => V::List(items.into_iter().map(|i| V::Str(match i {
                        V::Id { display, .. } => display,
                        v => v.to_text(),
                    })).collect()),
                    V::Null => V::Null,
                    v => V::List(vec![V::Str(v.to_text())]),
                });
            }
            // Connector pages (`ReceiveConnectors.xaml`, `SendConnectors.xaml`): `connector_fns`
            ["ddiutil", "bytequantifiedsizetombstring"] => {
                need(1)?;
                return Ok(super::connector_fns::byte_quantified_size_to_mb_string(&ev(0)?));
            }
            ["ddiutil", "mbstringtobytequantifiedsize"] => {
                need(1)?;
                return super::connector_fns::mb_string_to_bytes(&ev(0)?, false);
            }
            ["ddiutil", "mbstringtounlimitedbytequantifiedsize"] => {
                need(1)?;
                return super::connector_fns::mb_string_to_bytes(&ev(0)?, true);
            }
            ["serverpickerservice", "extractserverid"] => {
                need(1)?;
                return super::connector_fns::extract_server_id(&ev(0)?);
            }
            ["ddiutil", "retractusernamefrompscredential"] => {
                need(1)?;
                return Ok(super::connector_fns::credential_user(&ev(0)?));
            }
            ["ddiutil", "retractplainpasswordfrompscredential"] => {
                need(1)?;
                return Ok(super::connector_fns::credential_password(&ev(0)?));
            }
            ["stringextension", "tosecurestring"] => {
                need(1)?;
                return super::connector_fns::to_secure_string(&ev(0)?, &s.host.string("PasswordNotSetError").unwrap_or_else(|| "Password is not set.".into()));
            }
            ["stringextension", "topscredential"] => {
                need(2)?;
                return super::connector_fns::to_ps_credential(&ev(0)?, &ev(1)?, &s.host.string("UserNameNotSetError").unwrap_or_else(|| "User name is not set.".into()));
            }
            // a cast to `SecureString`: the value already is one
            ["securestring"] => {
                need(1)?;
                return ev(0);
            }
            ["ddiutil", "zerotounlimited"] => {
                need(1)?;
                let v = ev(0)?;
                return Ok(if v.to_text() == "0" { V::Str("Unlimited".into()) } else { v });
            }
            // `StringExtension` / `Office365GroupHelper` / `DistributionGroupHelper` (named in `Service.LambdaExpressionHelper`).
            // `StringExtension.NullIfEmpty(string)`: null for null or "".
            ["stringextension", "nullifempty"] => {
                need(1)?;
                return Ok(match ev(0)? {
                    V::Null => V::Null,
                    v => match v.to_text() {
                        t if t.is_empty() => V::Null,
                        t => V::Str(t),
                    },
                });
            }
            ["stringextension", "anrtorecipientfilterstring"] => {
                need(2)?;
                return super::helpers::anr_to_recipient_filter_string(&ev(0)?, &ev(1)?).map_err(invoked);
            }
            ["stringextension", "ffoanrtorecipientfilterstring"] => {
                need(1)?;
                return Ok(super::helpers::ffo_anr_to_recipient_filter_string(&ev(0)?));
            }
            ["stringextension", "torecipeintfilterstring"] => {
                need(2)?;
                return super::helpers::to_recipient_filter_string(&ev(0)?, &ev(1)?.to_text()).map_err(invoked);
            }
            ["stringextension", "togroupfilterstring"] => {
                need(2)?;
                return Ok(super::helpers::to_group_filter_string(&ev(0)?, &ev(1)?));
            }
            ["stringextension", "topropertiesstring"] => {
                need(3)?;
                return Ok(super::helpers::to_properties_string(&ev(0)?, &ev(1)?, &ev(2)?));
            }
            ["stringextension", "toarrayofstrings"] | ["ddiutil", "tostringarray"] => {
                need(1)?;
                return Ok(super::helpers::to_array_of_strings(&ev(0)?));
            }
            ["office365grouphelper", "generaterecipienttypedetailstext"] => {
                need(1)?;
                return Ok(super::helpers::generate_recipient_type_details_text(&ev(0)?, s.host));
            }
            ["distributiongrouphelper", "generategrouptypetext"] | ["office365grouphelper", "generategrouptypetext"] => {
                need(1)?;
                return super::helpers::generate_group_type_text(&ev(0)?, s.host).map_err(invoked);
            }
            ["distributiongrouphelper", "getsupportedrecipienttypedetailsarray"] => return Ok(super::group_helpers::supported_recipient_type_details_array()),
            ["distributiongrouphelper", "getsuggestionfilterstring"] => {
                need(1)?;
                return Ok(super::group_helpers::suggestion_filter_string(&ev(0)?, super::group_helpers::SUPPORTED_RECIPIENT_TYPE_DETAILS));
            }
            ["distributiongrouphelper", "generaterecipienttypedetailsfilter"] => {
                need(1)?;
                return super::helpers::to_recipient_filter_string(&ev(0)?, &format!("RecipientTypeDetails -eq '{}'", super::group_helpers::SUPPORTED_RECIPIENT_TYPE_DETAILS));
            }
            ["distributiongrouphelper", "isunifiedgrouprestorationenabled"] => return Ok(V::Bool(false)),
            // `EacFlightProvider.IsFeatureEnabled("Eac.ModernGroupsAllowAddingGuestInO365GroupMembership")`: off (cloud flight)
            ["office365grouphelper", "isallowguestincontactsandmembershipenabled"] => return Ok(V::Bool(false)),
            ["office365grouphelper", "isgroupmanageablebycurrentuser"] => {
                need(2)?;
                return Ok(V::Bool(super::group_helpers::is_group_manageable_by_current_user(&ev(0)?)));
            }
            ["office365grouphelper", "getsupportedrecipienttypedetailsforsenderrestrictionsarray"] => return Ok(super::helpers::supported_recipient_types_for_sender_restrictions()),
            ["mailcontactcodebehind", "getcountryorregionname"] => {
                need(1)?;
                return Ok(match ev(0)? {
                    V::Null => V::Null,
                    v => V::Str(v.to_text()),
                });
            }
            // `FilterEmailAddesses`: the secondary SMTP addresses (`SmtpProxyAddress`, not primary), ordered by address.
            ["mailcontactcodebehind", "filteremailaddesses"] => {
                need(1)?;
                return Ok(match ev(0)? {
                    V::List(l) => {
                        let mut v: Vec<String> = l
                            .iter()
                            .map(V::to_text)
                            .filter_map(|a| a.split_once(':').filter(|(p, _)| *p == "smtp").map(|(_, addr)| addr.to_owned()))
                            .collect();
                        v.sort_by(|a, b| culture_cmp(a, b));
                        V::List(v.into_iter().map(V::Str).collect())
                    }
                    _ => V::Null,
                });
            }
            ["mailcontactcodebehind", "getfilterbynamestring"] | ["mailuser", "getfilterbynamestring"] => {
                need(1)?;
                return Ok(V::Str(format!("Name -eq '{}'", ev(0)?.to_text().replace('\'', "''"))));
            }
            ["identity"] if args.len() == 2 => {
                return Ok(V::Id { raw: ev(0)?.to_text(), display: ev(1)?.to_text() });
            }
            ["identity"] => {
                need(1)?;
                return Ok(match ev(0)? {
                    id @ V::Id { .. } => id,
                    v => V::Id { raw: v.to_text(), display: v.to_text() },
                });
            }
            // Enum casts and `IList`: the value is already the name / the list.
            // `MobileDeviceInfo(row)`: the data contract of the dialog's device row, already a dictionary here
            ["recipienttypedetails"] | ["archivestate"] | ["ilist"] | ["mobiledeviceinfo"] | ["deviceaccessstatereason"] | ["publicfolder"] | ["publicfolderpermissioninfo"] => {
                need(1)?;
                return ev(0);
            }
            // The client's array as the multivalued parameter.
            ["mailboxpropertieshelper", "arraytomvp"] => {
                need(1)?;
                return match ev(0)? {
                    v @ V::List(_) => Ok(v),
                    _ => Err(ExprError::Fault("The value should be an array.\r\nParameter name: val".into())),
                };
            }
            ["remotedomaincodebehind", "converttnefenabled"] => {
                need(1)?;
                let t = ev(0)?;
                return Ok(match t.to_text().trim() {
                    s if s.eq_ignore_ascii_case("true") => V::Bool(true),
                    s if s.eq_ignore_ascii_case("false") => V::Bool(false),
                    _ => V::Null,
                });
            }
            ["mailboxpropertieshelper", "unlimitedbytequantifiedsizetostring"] => {
                need(1)?;
                return Ok(V::Str(super::helpers::unlimited_size_to_bytes_string(&ev(0)?)));
            }
            // `MailboxPropertiesHelper.HasExplicitPermission(sid, dictionary)`: the flag of the key, false when it is not there.
            ["mailboxpropertieshelper", "hasexplicitpermission"] => {
                need(2)?;
                let (sid, dict) = (ev(0)?.to_text(), ev(1)?);
                return Ok(V::Bool(match dict {
                    V::Obj(o) => o.iter().find(|(k, _)| *k == sid).and_then(|(_, v)| v.as_bool()).unwrap_or(false),
                    _ => false,
                }));
            }
            // `MailboxPropertiesHelper.GetHoldDescription(holdIds)`: none, one or `n` holds (`Strings.MailboxUnderNoHold/OneHold/MultipleHolds`).
            ["mailboxpropertieshelper", "getholddescription"] => {
                need(1)?;
                let n = match ev(0)? {
                    V::List(l) => l.len(),
                    V::Null => 0,
                    v if v.to_text().is_empty() => 0,
                    _ => 1,
                };
                let key = match n {
                    0 => "MailboxUnderNoHold",
                    1 => "MailboxUnderOneHold",
                    _ => "MailboxUnderMultipleHolds",
                };
                let text = s.host.string(key).ok_or_else(|| ExprError::Eval(format!("the string 'Strings.{key}' is not in the string table")))?;
                return Ok(V::Str(text.replace("{0}", &n.to_string())));
            }
            ["mailboxpropertieshelper", "resolveextendedorgnaizationunit"] => {
                need(1)?;
                return Ok(match ev(0)? {
                    V::Id { display, .. } => V::Str(display),
                    V::Str(t) => V::Str(t),
                    _ => V::Null,
                });
            }
            ["identity", "fromexecutinguserid"] => {
                let (raw, display) = s.host.executing_user();
                return Ok(V::Id { raw, display });
            }
            // `Servers.xaml` and `Databases.xaml`: `server_fns`
            ["serverversion"] => {
                need(1)?;
                return super::server_fns::server_version(&ev(0)?);
            }
            ["enhancedtimespan"] => {
                need(1)?;
                return super::server_fns::time_span(&ev(0)?);
            }
            ["rtlutil", "converttodecodedbidistring"] => {
                need(2)?;
                return Ok(super::server_fns::decoded_bidi(&ev(0)?));
            }
            ["virtualdirectoryservice", "getwebsitenamefromvdirname"] => {
                need(1)?;
                return Ok(super::server_fns::web_site_name(&ev(0)?));
            }
            ["virtualdirectoryservice", "authenticationmethodstotext"] => {
                need(1)?;
                return Ok(super::server_fns::authentication_methods_text(&ev(0)?));
            }
            ["serversservice", "countmountedcopy"] => {
                need(1)?;
                return Ok(super::server_fns::count_mounted(&ev(0)?));
            }
            ["serversservice", "iscurrentexchangemajorversion"] => {
                need(1)?;
                return Ok(super::server_fns::is_current_major(&ev(0)?));
            }
            ["mastertype"] => {
                need(1)?;
                return ev(0);
            }
            _ => {}
        }
    }
    // Instance methods: `x.Name(args)`.
    if let Ast::Member(base, name) = f {
        let recv = eval(base, s, p, d)?;
        let ev = |i: usize| -> Result<V, ExprError> { args.get(i).map_or(Ok(V::Null), |a| eval(a, s, p, d)) };
        if let Some(v) = super::server_fns::version_method(&recv, name) {
            return Ok(v);
        }
        return match name.to_ascii_lowercase().as_str() {
            "tostring" => Ok(V::Str(recv.to_text())),
            "trim" => Ok(V::Str(recv.to_text().trim().to_owned())),
            "tolower" | "tolowerinvariant" => Ok(V::Str(recv.to_text().to_lowercase())),
            "toupper" | "toupperinvariant" => Ok(V::Str(recv.to_text().to_uppercase())),
            "equals" => {
                let o = ev(0)?;
                Ok(V::Bool(equals(&recv, &o) || (matches!(recv, V::Null) && matches!(o, V::Null))))
            }
            "contains" => {
                let needle = ev(0)?;
                Ok(V::Bool(match &recv {
                    V::List(l) => l.iter().any(|x| equals(x, &needle)),
                    V::Str(t) => t.contains(&needle.to_text()),
                    _ => false,
                }))
            }
            "toarrayofstrings" | "tostringarray" => Ok(super::helpers::to_array_of_strings(&recv)),
            "startswith" => Ok(V::Bool(recv.to_text().starts_with(&ev(0)?.to_text()))),
            "endswith" => Ok(V::Bool(recv.to_text().ends_with(&ev(0)?.to_text()))),
            // `String.LastIndexOf(string)` (ordinal for a one character text; -1 when absent) and `String.Substring(start[, length])`
            // count UTF-16 units: the text of an address or a name has none outside the BMP that these workflows measure.
            "lastindexof" => {
                let (t, n) = (recv.to_text(), ev(0)?.to_text());
                Ok(V::Int(t.rfind(&n).map_or(-1, |b| t[..b].encode_utf16().count() as i64)))
            }
            "substring" => {
                let t = recv.to_text();
                let units: Vec<u16> = t.encode_utf16().collect();
                let int = |v: V| match v {
                    V::Int(i) => Some(i),
                    V::Str(s) => s.trim().parse().ok(),
                    _ => None,
                };
                let start = int(ev(0)?).ok_or_else(|| ExprError::Eval("Specified cast is not valid.".into()))?;
                let len = if args.len() > 1 { Some(int(ev(1)?).ok_or_else(|| ExprError::Eval("Specified cast is not valid.".into()))?) } else { None };
                if start < 0 {
                    return err("StartIndex cannot be less than zero.\r\nParameter name: startIndex");
                }
                if len.is_some_and(|l| l < 0) {
                    return err("Length cannot be less than zero.\r\nParameter name: length");
                }
                let end = len.map_or(Some(units.len() as i64), |l| start.checked_add(l));
                if start > units.len() as i64 || end.is_none_or(|e| e > units.len() as i64) {
                    return err("Index and length must refer to a location within the string.\r\nParameter name: length");
                }
                Ok(V::Str(String::from_utf16_lossy(&units[start as usize..end.unwrap_or(0) as usize])))
            }
            _ => Err(ExprError::Unsupported(format!(".{name}()"))),
        };
    }
    Err(ExprError::Unsupported(dotted(f).map_or_else(|| "(call)".into(), |p| p.join("."))))
}

/// `String.Format`: `{n}`, `{n,w}`, `{n:fmt}` (the format part is ignored), `{{` and `}}`.
fn format_composite(fmt: &str, vals: &[V]) -> Result<String, ExprError> {
    let mut out = String::new();
    let c: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '{' if c.get(i + 1) == Some(&'{') => {
                out.push('{');
                i += 2;
            }
            '}' if c.get(i + 1) == Some(&'}') => {
                out.push('}');
                i += 2;
            }
            '{' => {
                let end = c[i..].iter().position(|x| *x == '}').ok_or_else(|| ExprError::Eval("input string was not in a correct format".into()))? + i;
                let spec: String = c[i + 1..end].iter().collect();
                let idx = spec.split([',', ':']).next().unwrap_or("").trim().parse::<usize>().map_err(|_| ExprError::Eval("input string was not in a correct format".into()))?;
                let v = vals.get(idx).ok_or_else(|| ExprError::Eval("index (zero based) must be greater than or equal to zero and less than the size of the argument list".into()))?;
                out.push_str(&v.to_text());
                i = end + 1;
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
        if out.len() > MAX_STRING {
            return err("string too long");
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct H;
    impl ExprHost for H {
        fn is_in_role(&self, role: &str) -> bool {
            role == "Set-Ok"
        }
        fn string(&self, name: &str) -> Option<String> {
            (name == "DefaultFmt").then(|| "{0} (default domain)".to_owned())
        }
        fn enum_text(&self, v: &str) -> String {
            if v == "InternalRelay" { "Internal relay".into() } else { v.to_owned() }
        }
        fn executing_user(&self) -> (String, String) {
            ("g".into(), "Me".into())
        }
    }

    fn run(text: &str, row: &[(&str, V)], input: &[(&str, V)]) -> Result<V, ExprError> {
        let (mut r, mut i) = (Row::default(), Row::default());
        row.iter().for_each(|(k, v)| r.set(k, v.clone()));
        input.iter().for_each(|(k, v)| i.set(k, v.clone()));
        compile(text)?.eval(&Scope { row: Some(&r), input: &i, host: &H })
    }

    /// `Identity(raw, display)` is the two argument constructor of `ecp:Identity`.
    #[test]
    fn strings_have_no_backslash_escape_and_identity_takes_two_arguments() {
        assert_eq!(run("=>String.Compare(string(@0[\"P\"]), \"\\\") == 0", &[("P", V::Str("\\".into()))], &[]).unwrap(), V::Bool(true));
        assert_eq!(run("=>\"a\"\"b\"", &[], &[]).unwrap(), V::Str("a\"b".into()));
        assert_eq!(run("=>IIF(String(@0[\"T\"])=\"x\",1,2)", &[("T", V::Str("x".into()))], &[]).unwrap(), V::Int(1));
        assert_eq!(run("=>Identity(String(@0[\"E\"]),String(@0[\"N\"]))", &[("E", V::Str("0A".into())), ("N", V::Str("Name".into()))], &[]).unwrap(), V::Id { raw: "0A".into(), display: "Name".into() });
    }

    #[test]
    fn the_original_expressions() {
        // From the shapes of the original files (AcceptedDomains.xaml and the like).
        assert_eq!(run("=> !DDIUtil.IsInRole(\"Set-AcceptedDomain\")", &[], &[]).unwrap(), V::Bool(true));
        assert_eq!(run("=> !DDIUtil.IsInRole(\"Set-Ok\")", &[], &[]).unwrap(), V::Bool(false));
        let f = "Name,Default=>IIF(Boolean(@0[Default]), String.Format(Strings.DefaultFmt.ToString(), String(@0[Name])), String(@0[Name]))";
        assert_eq!(run(f, &[("Name", V::str("a.test")), ("Default", V::Bool(true))], &[]).unwrap(), V::str("a.test (default domain)"));
        assert_eq!(run(f, &[("Name", V::str("a.test")), ("Default", V::Bool(false))], &[]).unwrap(), V::str("a.test"));
        assert_eq!(run("DomainType=>DDIUtil.EnumToLocalizedString(@0[DomainType])", &[("DomainType", V::str("InternalRelay"))], &[]).unwrap(), V::str("Internal relay"));
        assert_eq!(run("SearchText=>DDIHelper.AsteriskAround(String(@1[SearchText]).Trim())", &[], &[("SearchText", V::str("  zz "))]).unwrap(), V::str("*zz*"));
        assert_eq!(run("SearchText=>!DDIHelper.IsEmptyValue(@1[SearchText])", &[], &[]).unwrap(), V::Bool(false));
        assert_eq!(run("=>IIF(true.Equals(DDIHelper.IsFFO()), 2000, DDIHelper.GetListDefaultResultSize)", &[], &[]).unwrap(), V::Int(500));
        assert_eq!(run("=>Int32.MaxValue", &[], &[]).unwrap(), V::Int(i64::from(i32::MAX)));
        assert_eq!(run("Identity=>Identity(@1[\"Identity\"]).RawIdentity", &[], &[("Identity", V::Id { raw: "g1".into(), display: "n".into() })]).unwrap(), V::str("g1"));
        assert_eq!(run("a,b=>@0[a] == null || DBNull.Value.Equals(@0[b])", &[], &[]).unwrap(), V::Bool(true));
        assert_eq!(run("=>1 + 2 * 3 == 7 && \"a\" + 1 != \"a2\"", &[], &[]).unwrap(), V::Bool(true));
        assert_eq!(run("x=>x", &[], &[]).unwrap(), V::str("x"), "a lambda parameter is its own name");
    }

    #[test]
    fn short_circuit_and_errors() {
        assert_eq!(run("=>false && @0[\"x\"].Foo()", &[], &[]).unwrap(), V::Bool(false));
        assert!(matches!(run("=>NoSuch.Func(1)", &[], &[]), Err(ExprError::Unsupported(_))));
        assert!(matches!(run("=>Strings.Missing", &[], &[]), Err(ExprError::Eval(_))));
        assert!(matches!(run("=>1 / 0", &[], &[]), Err(ExprError::Eval(_))));
        assert!(matches!(compile("no arrow"), Err(ExprError::Parse(..))));
        assert!(matches!(compile("=>(1 +"), Err(ExprError::Parse(..))));
    }

    #[test]
    fn hostile_input_never_panics_and_is_bounded() {
        let deep = format!("=>{}1{}", "(".repeat(5000), ")".repeat(5000));
        assert!(compile(&deep).is_err());
        let nots = format!("=>{}true", "!".repeat(5000));
        assert!(compile(&nots).is_err());
        assert!(compile(&format!("=>{}", "1+".repeat(4000))).is_err());
        for junk in ["=>@", "=>@2[1]", "=>\"abc", "=>'a", "=>a.", "=>.a", "=>f(,)", "=>[1]", "=>)(", "=>99999999999999999999", "=>\u{0}", "=>@0[", "=>1 <> 2 and not false"] {
            let _ = compile(junk).and_then(|c| c.eval(&Scope { row: None, input: &Row::default(), host: &H }));
        }
        // The source length is capped, so a doubling expression cannot grow without bound.
        let mut e = "\"aaaaaaaaaaaaaaaaaaaa\"".to_owned();
        for _ in 0..12 {
            e = format!("({e}+{e})");
        }
        assert!(compile(&format!("=>{e}")).is_err());
    }

    #[test]
    fn culture_order_matches_the_lab_list() {
        // analysis/live/ecp/bodies/v-mailboxes.json: "aaa ddd" < "Administrator" < "REA Test ...".
        let mut v = vec!["REA Test reatest1", "Administrator", "aaa ddd"];
        v.sort_by(|a, b| culture_cmp(a, b));
        assert_eq!(v, ["aaa ddd", "Administrator", "REA Test reatest1"]);
        assert!(culture_cmp("a", "A").is_lt());
    }
}
