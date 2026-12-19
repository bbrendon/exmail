//! A small evaluator for the ASPX page templates of the Exchange client files (`default.aspx`, `logon.aspx`).
//!
//! The templates are Exchange's own markup with `<%= expr %>` output expressions, `<% if (...) { %> ... <% } %>`
//! blocks, `foreach` loops and statement calls such as `<% WriteUserSpecificScripts(); %>`, evaluated in Exchange by the
//! page class (`Default` / `DefaultPageBase`, `Logon`). This evaluator reads the template from the client directory and
//! evaluates the subset of C# the templates use against a [`Page`] that supplies the values, so the page served is
//! Exchange's page filled with exmail's values. Nothing of the templates is stored in exmail.
//!
//! Supported: output expressions, `if` / `else if` / `else`, `foreach (var x in Call())`, statement calls, directives
//! and `<%-- --%>` comments (dropped), and expressions with string/int/bool literals, member paths, calls, `!`, `+`,
//! `==`, `!=`, `&&`, `||` and `?:`. Anything else is an error (the page is then not served rather than served wrong).

use std::fmt::Write;

/// A value of the expression language.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Str(String),
    Bool(bool),
    Int(i64),
    List(Vec<String>),
    Null,
}

impl Val {
    pub fn text(&self) -> String {
        match self {
            Val::Str(s) => s.clone(),
            Val::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
            Val::Int(i) => i.to_string(),
            Val::List(_) | Val::Null => String::new(),
        }
    }
    fn truthy(&self) -> bool {
        matches!(self, Val::Bool(true))
    }
}

/// What the page class provides.
pub trait Page {
    /// A member path (`IsRtl`, `UserAgent.Layout`, `LayoutType.Mouse`). `None`: unknown (an error).
    fn value(&self, path: &str) -> Option<Val>;
    /// A call with arguments (`InlineStyles("x.css", true)`, `string.IsNullOrEmpty(x)`, `GetBootScripts()`).
    fn call(&self, name: &str, args: &[Val]) -> Option<Val>;
    /// A statement call that writes to the page (`WriteSlabsManifest(Response.OutputStream)`). `false`: unknown.
    fn statement(&self, name: &str, out: &mut String) -> bool;
}

#[derive(Debug)]
enum Expr {
    Lit(Val),
    Path(String),
    Call(String, Vec<Expr>),
    Not(Box<Expr>),
    Bin(Box<Expr>, Op, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Add,
    Eq,
    Ne,
    And,
    Or,
}

#[derive(Debug)]
enum Node {
    Text(String),
    Out(Expr),
    /// A statement call: its name and the call expression (`Response.Write(x);`, `WriteScripts(Response.Output);`).
    Stmt(String, Expr),
    /// `string name = expr;`
    Let(String, Expr),
    If(Vec<(Option<Expr>, Vec<Node>)>),
    Foreach(String, Expr, Vec<Node>),
}

// ------------------------------------------------------------------------------------------------ expressions

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Int(i64),
    Sym(&'static str),
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '"' {
            let mut v = String::new();
            i += 1;
            while i < c.len() && c[i] != '"' {
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                    v.push(match c[i] {
                        'n' => '\n',
                        't' => '\t',
                        o => o,
                    });
                } else {
                    v.push(c[i]);
                }
                i += 1;
            }
            if i >= c.len() {
                return Err("unterminated string".into());
            }
            i += 1;
            out.push(Tok::Str(v));
        } else if ch.is_ascii_digit() {
            let st = i;
            while i < c.len() && c[i].is_ascii_digit() {
                i += 1;
            }
            out.push(Tok::Int(c[st..i].iter().collect::<String>().parse().map_err(|_| "bad number")?));
        } else if ch.is_alphabetic() || ch == '_' {
            let st = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_' || c[i] == '.') {
                i += 1;
            }
            out.push(Tok::Ident(c[st..i].iter().collect()));
        } else {
            let two: String = c[i..(i + 2).min(c.len())].iter().collect();
            let sym = match two.as_str() {
                "&&" => Some("&&"),
                "||" => Some("||"),
                "==" => Some("=="),
                "!=" => Some("!="),
                _ => None,
            };
            if let Some(s) = sym {
                out.push(Tok::Sym(s));
                i += 2;
                continue;
            }
            let one = match ch {
                '(' => "(",
                ')' => ")",
                ',' => ",",
                '?' => "?",
                ':' => ":",
                '!' => "!",
                '+' => "+",
                other => return Err(format!("unexpected character {other:?}")),
            };
            out.push(Tok::Sym(one));
            i += 1;
        }
    }
    Ok(out)
}

struct Parser {
    t: Vec<Tok>,
    p: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.p)
    }
    fn eat(&mut self, s: &str) -> bool {
        if matches!(self.peek(), Some(Tok::Sym(x)) if *x == s) {
            self.p += 1;
            true
        } else {
            false
        }
    }
    fn expr(&mut self) -> Result<Expr, String> {
        let c = self.or()?;
        if self.eat("?") {
            let a = self.expr()?;
            if !self.eat(":") {
                return Err("expected ':'".into());
            }
            let b = self.expr()?;
            return Ok(Expr::Cond(Box::new(c), Box::new(a), Box::new(b)));
        }
        Ok(c)
    }
    fn or(&mut self) -> Result<Expr, String> {
        let mut l = self.and()?;
        while self.eat("||") {
            l = Expr::Bin(Box::new(l), Op::Or, Box::new(self.and()?));
        }
        Ok(l)
    }
    fn and(&mut self) -> Result<Expr, String> {
        let mut l = self.eq()?;
        while self.eat("&&") {
            l = Expr::Bin(Box::new(l), Op::And, Box::new(self.eq()?));
        }
        Ok(l)
    }
    fn eq(&mut self) -> Result<Expr, String> {
        let mut l = self.add()?;
        loop {
            let op = if self.eat("==") {
                Op::Eq
            } else if self.eat("!=") {
                Op::Ne
            } else {
                return Ok(l);
            };
            l = Expr::Bin(Box::new(l), op, Box::new(self.add()?));
        }
    }
    fn add(&mut self) -> Result<Expr, String> {
        let mut l = self.unary()?;
        while self.eat("+") {
            l = Expr::Bin(Box::new(l), Op::Add, Box::new(self.unary()?));
        }
        Ok(l)
    }
    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat("!") {
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        self.primary()
    }
    fn primary(&mut self) -> Result<Expr, String> {
        match self.t.get(self.p).cloned() {
            Some(Tok::Str(s)) => {
                self.p += 1;
                Ok(Expr::Lit(Val::Str(s)))
            }
            Some(Tok::Int(i)) => {
                self.p += 1;
                Ok(Expr::Lit(Val::Int(i)))
            }
            Some(Tok::Ident(id)) => {
                self.p += 1;
                match id.as_str() {
                    "true" => return Ok(Expr::Lit(Val::Bool(true))),
                    "false" => return Ok(Expr::Lit(Val::Bool(false))),
                    "null" => return Ok(Expr::Lit(Val::Null)),
                    _ => {}
                }
                if self.eat("(") {
                    let mut args = Vec::new();
                    if !self.eat(")") {
                        loop {
                            args.push(self.expr()?);
                            if self.eat(")") {
                                break;
                            }
                            if !self.eat(",") {
                                return Err("expected ',' or ')'".into());
                            }
                        }
                    }
                    Ok(Expr::Call(id, args))
                } else {
                    Ok(Expr::Path(id))
                }
            }
            Some(Tok::Sym("(")) => {
                self.p += 1;
                let e = self.expr()?;
                if !self.eat(")") {
                    return Err("expected ')'".into());
                }
                Ok(e)
            }
            other => Err(format!("unexpected token {other:?}")),
        }
    }
}

fn parse_expr(s: &str) -> Result<Expr, String> {
    let mut p = Parser { t: lex(s)?, p: 0 };
    let e = p.expr()?;
    if p.p != p.t.len() {
        return Err(format!("trailing tokens in {s:?}"));
    }
    Ok(e)
}

fn eval(e: &Expr, page: &dyn Page) -> Result<Val, String> {
    Ok(match e {
        Expr::Lit(v) => v.clone(),
        Expr::Path(p) => page.value(p).ok_or_else(|| format!("unknown value {p}"))?,
        Expr::Call(n, a) => {
            let args = a.iter().map(|x| eval(x, page)).collect::<Result<Vec<_>, _>>()?;
            page.call(n, &args).ok_or_else(|| format!("unknown call {n}"))?
        }
        Expr::Not(x) => Val::Bool(!eval(x, page)?.truthy()),
        Expr::Cond(c, a, b) => {
            if eval(c, page)?.truthy() {
                eval(a, page)?
            } else {
                eval(b, page)?
            }
        }
        Expr::Bin(l, op, r) => match op {
            Op::And => Val::Bool(eval(l, page)?.truthy() && eval(r, page)?.truthy()),
            Op::Or => Val::Bool(eval(l, page)?.truthy() || eval(r, page)?.truthy()),
            Op::Eq => Val::Bool(eval(l, page)? == eval(r, page)?),
            Op::Ne => Val::Bool(eval(l, page)? != eval(r, page)?),
            Op::Add => Val::Str(eval(l, page)?.text() + &eval(r, page)?.text()),
        },
    })
}

// ------------------------------------------------------------------------------------------------ template

/// A parsed template.
pub struct Template {
    nodes: Vec<Node>,
}

enum Block {
    Expr(String),
    Code(String),
    /// A directive: produces nothing.
    Directive,
}

fn split(src: &str) -> Result<Vec<Result<String, Block>>, String> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find("<%") {
        if i > 0 {
            out.push(Ok(rest[..i].to_owned()));
        }
        let after = &rest[i + 2..];
        if let Some(c) = after.strip_prefix("--") {
            let end = c.find("--%>").ok_or("unterminated comment")?;
            rest = &c[end + 4..];
            continue;
        }
        let end = after.find("%>").ok_or("unterminated <% block")?;
        let body = &after[..end];
        rest = &after[end + 2..];
        if body.starts_with('@') {
            out.push(Err(Block::Directive));
            continue;
        }
        if let Some(e) = body.trim_start().strip_prefix('=') {
            out.push(Err(Block::Expr(e.trim().to_owned())));
        } else {
            for item in code_items(body)? {
                out.push(Err(Block::Code(item)));
            }
        }
    }
    if !rest.is_empty() {
        out.push(Ok(rest.to_owned()));
    }
    // The text on both sides of a comment is one literal.
    let mut merged: Vec<Result<String, Block>> = Vec::new();
    for p in out {
        match (merged.last_mut(), p) {
            (Some(Ok(prev)), Ok(next)) => prev.push_str(&next),
            (_, p) => merged.push(p),
        }
    }
    let out = merged;
    // ASP.NET drops the white space that stands alone between two code blocks or next to a directive.
    let codeish = |p: Option<&Result<String, Block>>| matches!(p, Some(Err(Block::Code(_) | Block::Directive)));
    let directive = |p: Option<&Result<String, Block>>| matches!(p, Some(Err(Block::Directive)));
    let mut kept: Vec<Result<String, Block>> = Vec::new();
    for i in 0..out.len() {
        if let Ok(t) = &out[i]
            && t.trim().is_empty()
            && ((codeish(i.checked_sub(1).and_then(|j| out.get(j))) && (codeish(out.get(i + 1)) || matches!(out.get(i + 1), Some(Err(Block::Expr(_)))) || out.get(i + 1).is_none()))
                || directive(i.checked_sub(1).and_then(|j| out.get(j)))
                || directive(out.get(i + 1)))
        {
            continue;
        }
        kept.push(match &out[i] {
            Ok(t) => Ok(t.clone()),
            Err(Block::Expr(e)) => Err(Block::Expr(e.clone())),
            Err(Block::Code(c)) => Err(Block::Code(c.clone())),
            Err(Block::Directive) => Err(Block::Directive),
        });
    }
    kept.retain(|p| !matches!(p, Err(Block::Directive)));
    Ok(kept)
}

/// The line without a trailing `// comment` (a `//` inside a string literal is text).
fn strip_line_comment(l: &str) -> &str {
    let b = l.as_bytes();
    let mut in_str = false;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if in_str => i += 1,
            b'"' => in_str = !in_str,
            b'/' if !in_str && b.get(i + 1) == Some(&b'/') => return &l[..i],
            _ => {}
        }
        i += 1;
    }
    l
}

/// Splits the text of one `<% %>` block into its statements (`if (c) {`, `} else if (c) {`, `} else {`, `}`,
/// `foreach (...) {`, `Call();`), dropping `//` comments.
fn code_items(body: &str) -> Result<Vec<String>, String> {
    let text: String = body.lines().map(strip_line_comment).collect::<Vec<_>>().join(" ");
    let c: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let word_at = |i: usize, w: &str| -> bool {
        let wc: Vec<char> = w.chars().collect();
        c.len() >= i + wc.len() && c[i..i + wc.len()] == wc[..] && !c.get(i + wc.len()).is_some_and(|x| x.is_alphanumeric() || *x == '_')
    };
    // Reads up to the `)` closing the `(` at position `i`; returns the text, the position after it (after the `{` when
    // there is one) and whether a `{` follows (otherwise a single statement does).
    let head = |mut i: usize| -> Result<(String, usize, bool), String> {
        let st = i;
        while i < c.len() && c[i] != '(' {
            i += 1;
        }
        let mut depth = 0;
        let mut in_str = false;
        while i < c.len() {
            match c[i] {
                '\\' if in_str => i += 1,
                '"' => in_str = !in_str,
                '(' if !in_str => depth += 1,
                ')' if !in_str => {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let h: String = c[st..i].iter().collect();
        while i < c.len() && c[i].is_whitespace() {
            i += 1;
        }
        if c.get(i) == Some(&'{') { Ok((h.trim().to_owned(), i + 1, true)) } else { Ok((h.trim().to_owned(), i, false)) }
    };
    // One statement up to its `;` (not one inside a string literal).
    let stmt = |mut i: usize| -> Result<(String, usize), String> {
        let st = i;
        let mut in_str = false;
        while i < c.len() && (in_str || c[i] != ';') {
            match c[i] {
                '\\' if in_str => i += 1,
                '"' => in_str = !in_str,
                _ => {}
            }
            i += 1;
        }
        if i >= c.len() {
            return Err(format!("unsupported code {:?}", c[st..].iter().collect::<String>().trim()));
        }
        Ok((c[st..i + 1].iter().collect::<String>().trim().to_owned(), i + 1))
    };
    while i < c.len() {
        if c[i].is_whitespace() {
            i += 1;
        } else if c[i] == '}' {
            i += 1;
            let mut j = i;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            if word_at(j, "else") {
                j += 4;
                while j < c.len() && c[j].is_whitespace() {
                    j += 1;
                }
                if word_at(j, "if") {
                    let (h, n, braced) = head(j + 2)?;
                    if !braced {
                        return Err("else if without braces after a braced block".into());
                    }
                    out.push(format!("}} else if {h} {{"));
                    i = n;
                } else if c.get(j) == Some(&'{') {
                    out.push("} else {".to_owned());
                    i = j + 1;
                } else {
                    return Err("bad else".into());
                }
            } else {
                out.push("}".to_owned());
            }
        } else if word_at(i, "else") {
            // `<% } %><% else { %>`: the `else` of a block closed in the block before.
            let mut j = i + 4;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            if word_at(j, "if") {
                let (h, n, braced) = head(j + 2)?;
                if !braced {
                    return Err("else if without braces".into());
                }
                out.push(format!("else if {h} {{"));
                i = n;
            } else if c.get(j) == Some(&'{') {
                out.push("else {".to_owned());
                i = j + 1;
            } else {
                return Err("bad else".into());
            }
        } else if word_at(i, "if") {
            let (h, n, braced) = head(i + 2)?;
            out.push(format!("if {h} {{"));
            i = n;
            if !braced {
                // `if (c) stmt; else if (c) stmt; else stmt;` without braces.
                let (st, n) = stmt(i)?;
                out.push(st);
                i = n;
                loop {
                    let mut j = i;
                    while j < c.len() && c[j].is_whitespace() {
                        j += 1;
                    }
                    if !word_at(j, "else") {
                        break;
                    }
                    j += 4;
                    while j < c.len() && c[j].is_whitespace() {
                        j += 1;
                    }
                    if word_at(j, "if") {
                        let (h, n, braced) = head(j + 2)?;
                        if braced {
                            return Err("braces after a brace-less if".into());
                        }
                        out.push(format!("}} else if {h} {{"));
                        let (st, n) = stmt(n)?;
                        out.push(st);
                        i = n;
                    } else {
                        out.push("} else {".to_owned());
                        let (st, n) = stmt(j)?;
                        out.push(st);
                        i = n;
                        break;
                    }
                }
                out.push("}".to_owned());
            }
        } else if word_at(i, "foreach") {
            let (h, n, braced) = head(i + 7)?;
            if !braced {
                return Err(format!("expected '{{' after {h:?}"));
            }
            out.push(format!("foreach {h} {{"));
            i = n;
        } else {
            let (st, n) = stmt(i)?;
            out.push(st);
            i = n;
        }
    }
    Ok(out)
}

impl Template {
    pub fn parse(src: &str) -> Result<Template, String> {
        let mut parts = split(src)?;
        // A `}` and an `else` in two blocks are one `} else`.
        let mut i = 0;
        while i + 1 < parts.len() {
            let join = matches!((&parts[i], &parts[i + 1]), (Err(Block::Code(a)), Err(Block::Code(b))) if a == "}" && (b.starts_with("else {") || b.starts_with("else if")));
            if join && let Err(Block::Code(b)) = parts.remove(i + 1) {
                parts[i] = Err(Block::Code(format!("}} {b}")));
            } else {
                i += 1;
            }
        }
        let mut it = parts.into_iter().peekable();
        let nodes = Self::block(&mut it, false)?;
        Ok(Template { nodes })
    }

    fn block(it: &mut std::iter::Peekable<std::vec::IntoIter<Result<String, Block>>>, nested: bool) -> Result<Vec<Node>, String> {
        let mut nodes = Vec::new();
        while let Some(p) = it.peek() {
            match p {
                Ok(_) => {
                    if let Some(Ok(t)) = it.next() {
                        nodes.push(Node::Text(t));
                    }
                }
                Err(Block::Directive) => {
                    it.next();
                }
                Err(Block::Expr(_)) => {
                    if let Some(Err(Block::Expr(e))) = it.next() {
                        // `<% =X %>` has a leading space: handled by the trim above.
                        nodes.push(Node::Out(parse_expr(&e).map_err(|m| format!("{m} in <%= {e} %>"))?));
                    }
                }
                Err(Block::Code(c)) => {
                    let c = c.clone();
                    if c == "}" || c.starts_with("} else") {
                        if nested {
                            return Ok(nodes);
                        }
                        return Err("unbalanced }".into());
                    }
                    it.next();
                    if let Some(rest) = c.strip_prefix("if").map(str::trim_start).filter(|r| r.starts_with('(')) {
                        nodes.push(Self::if_chain(it, rest)?);
                    } else if let Some(rest) = c.strip_prefix("foreach").map(str::trim_start).filter(|r| r.starts_with('(')) {
                        let inner = rest.trim_end().trim_end_matches('{').trim_end();
                        let inner = inner.strip_prefix('(').and_then(|i| i.strip_suffix(')')).ok_or("bad foreach")?;
                        let inner = inner.strip_prefix("var ").ok_or("foreach needs var")?;
                        let (var, expr) = inner.split_once(" in ").ok_or("foreach needs 'in'")?;
                        let body = Self::block(it, true)?;
                        Self::close(it)?;
                        nodes.push(Node::Foreach(var.trim().to_owned(), parse_expr(expr.trim())?, body));
                    } else if let Some(decl) = c.strip_prefix("string ").and_then(|d| d.strip_suffix(';')) {
                        let (name, expr) = decl.split_once('=').ok_or_else(|| format!("unsupported code block <% {c} %>"))?;
                        nodes.push(Node::Let(name.trim().to_owned(), parse_expr(expr.trim()).map_err(|m| format!("{m} in <% {c} %>"))?));
                    } else if let Some(call) = c.strip_suffix(';').filter(|c| c.contains('(') && c.ends_with(')')) {
                        let name = call.split('(').next().unwrap_or("").trim().to_owned();
                        if name.is_empty() || !name.chars().all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '.') {
                            return Err(format!("unsupported code block <% {c} %>"));
                        }
                        nodes.push(Node::Stmt(name, parse_expr(call).map_err(|m| format!("{m} in <% {c} %>"))?));
                    } else {
                        return Err(format!("unsupported code block <% {c} %>"));
                    }
                }
            }
        }
        if nested {
            return Err("missing }".into());
        }
        Ok(nodes)
    }

    fn close(it: &mut std::iter::Peekable<std::vec::IntoIter<Result<String, Block>>>) -> Result<(), String> {
        match it.next() {
            Some(Err(Block::Code(c))) if c == "}" => Ok(()),
            _ => Err("expected }".into()),
        }
    }

    /// `if (cond) {` already consumed (`rest` is the `(cond) {` text); reads the branches up to the closing brace.
    fn if_chain(it: &mut std::iter::Peekable<std::vec::IntoIter<Result<String, Block>>>, rest: &str) -> Result<Node, String> {
        fn cond(rest: &str) -> Result<Expr, String> {
            let r = rest.trim_end().trim_end_matches('{').trim_end();
            let r = r.strip_prefix('(').and_then(|r| r.strip_suffix(')')).ok_or_else(|| format!("bad condition {rest:?}"))?;
            parse_expr(r)
        }
        let mut branches = vec![(Some(cond(rest)?), Self::block(it, true)?)];
        loop {
            match it.next() {
                Some(Err(Block::Code(c))) if c == "}" => break,
                Some(Err(Block::Code(c))) if c.starts_with("} else") => {
                    let tail = c["} else".len()..].trim_start();
                    if let Some(r) = tail.strip_prefix("if") {
                        branches.push((Some(cond(r.trim_start())?), Self::block(it, true)?));
                    } else if tail == "{" {
                        branches.push((None, Self::block(it, true)?));
                    } else {
                        return Err(format!("bad else {c:?}"));
                    }
                }
                _ => return Err("expected } or else".into()),
            }
        }
        Ok(Node::If(branches))
    }

    /// Renders the template. `Err` when it uses something the page does not provide.
    pub fn render(&self, page: &dyn Page) -> Result<String, String> {
        let mut out = String::new();
        Self::run(&self.nodes, page, &mut out, &mut Vec::new())?;
        Ok(out)
    }

    fn run(nodes: &[Node], page: &dyn Page, out: &mut String, vars: &mut Vec<(String, String)>) -> Result<(), String> {
        struct Scoped<'a> {
            page: &'a dyn Page,
            vars: &'a [(String, String)],
        }
        impl Page for Scoped<'_> {
            fn value(&self, path: &str) -> Option<Val> {
                self.vars.iter().rev().find(|(n, _)| n == path).map(|(_, v)| Val::Str(v.clone())).or_else(|| self.page.value(path))
            }
            fn call(&self, name: &str, args: &[Val]) -> Option<Val> {
                self.page.call(name, args)
            }
            fn statement(&self, name: &str, out: &mut String) -> bool {
                self.page.statement(name, out)
            }
        }
        for n in nodes {
            let scoped = Scoped { page, vars };
            match n {
                Node::Text(t) => out.push_str(t),
                Node::Out(e) => {
                    let _ = write!(out, "{}", eval(e, &scoped)?.text());
                }
                Node::Stmt(name, call) => {
                    if name == "Response.Write" {
                        if let Expr::Call(_, args) = call {
                            for a in args {
                                let _ = write!(out, "{}", eval(a, &scoped)?.text());
                            }
                        }
                    } else if !page.statement(name, out) {
                        // A statement the page answers as a call: what it returns is written (`ThemeManager.Render...(w, ...)`).
                        let Expr::Call(_, args) = call else { return Err(format!("unknown statement {name}()")) };
                        let args = args.iter().map(|x| eval(x, &scoped)).collect::<Result<Vec<_>, _>>()?;
                        let v = page.call(name, &args).ok_or_else(|| format!("unknown statement {name}()"))?;
                        out.push_str(&v.text());
                    }
                }
                Node::Let(name, e) => {
                    let v = eval(e, &scoped)?.text();
                    vars.push((name.clone(), v));
                }
                Node::If(branches) => {
                    for (c, body) in branches {
                        let take = match c {
                            Some(c) => eval(c, &scoped)?.truthy(),
                            None => true,
                        };
                        if take {
                            Self::run(body, page, out, vars)?;
                            break;
                        }
                    }
                }
                Node::Foreach(var, e, body) => {
                    let Val::List(items) = eval(e, &scoped)? else { return Err("foreach over a non-list".into()) };
                    for it in items {
                        vars.push((var.clone(), it));
                        let r = Self::run(body, page, out, vars);
                        vars.pop();
                        r?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct P;
    impl Page for P {
        fn value(&self, path: &str) -> Option<Val> {
            match path {
                "IsRtl" => Some(Val::Bool(false)),
                "Layout" => Some(Val::Str("Mouse".into())),
                "LayoutType.Mouse" => Some(Val::Str("Mouse".into())),
                "Name" => Some(Val::Str("owa".into())),
                _ => None,
            }
        }
        fn call(&self, name: &str, args: &[Val]) -> Option<Val> {
            match name {
                "Scripts" => Some(Val::List(vec!["a.js".into(), "b.js".into()])),
                "string.IsNullOrEmpty" => Some(Val::Bool(args.first().is_none_or(|a| a.text().is_empty()))),
                _ => None,
            }
        }
        fn statement(&self, name: &str, out: &mut String) -> bool {
            if name == "Hello" {
                out.push_str("hello");
                true
            } else {
                false
            }
        }
    }

    #[test]
    fn evaluates_the_subset_the_templates_use() {
        let t = Template::parse(
            "<%@ Page Language=\"c#\" %><a dir=\"<%=IsRtl ? \"rtl\" : \"ltr\"%>\"><%-- gone --%><% if (Layout == LayoutType.Mouse) { %>M<% } else if (!IsRtl) { %>N<% } else { %>O<% } %>\
             <% foreach(var s in Scripts()) { %>[<%= \"p/\" + s %>]<% } %><% Hello(); %><% if (!string.IsNullOrEmpty(Name)) { %>named<% } %> <% =Name %>",
        )
        .unwrap();
        assert_eq!(t.render(&P).unwrap(), "<a dir=\"ltr\">M[p/a.js][p/b.js]hellonamedowa");
    }

    #[test]
    fn unknown_things_are_errors_not_blanks() {
        assert!(Template::parse("<%= Nope %>").unwrap().render(&P).is_err());
        assert!(Template::parse("<% Nope(); %>").unwrap().render(&P).is_err());
        assert!(Template::parse("<% if (true) { %>x").is_err());
        assert!(Template::parse("<% int x = 1; %>").is_err());
    }

    #[test]
    fn logon_page_constructs() {
        // `<% } %>` and `<% else { %>` in two blocks.
        let t = Template::parse("<% if (IsRtl) { %>a<% } %>\n<% else { %>b<% } %>").unwrap();
        assert_eq!(t.render(&P).unwrap(), "b");
        // `if` / `else if` / `else` with single statements and `Response.Write`; a `//` inside a string is not a comment.
        let src = "<%if (Name == \"x\")\n Response.Write(\"http://a\");\n else if (Name == \"owa\")\n Response.Write(\"b\" + Name); // note\n else\n Response.Write(\"c\");%>";
        assert_eq!(Template::parse(src).unwrap().render(&P).unwrap(), "bowa");
        // `string x = ...;` declares a value of the page.
        let t = Template::parse("<% string l = \"<a href=\\\"\" + Name + \"\\\">\"; %><%= l %>").unwrap();
        assert_eq!(t.render(&P).unwrap(), "<a href=\"owa\">");
        // A statement the page answers as a call writes what the call returns.
        let t = Template::parse("<% string.IsNullOrEmpty(Name); %>").unwrap();
        assert_eq!(t.render(&P).unwrap(), "False");
        // The white space after the last block of the file is dropped like the one between blocks.
        assert_eq!(Template::parse("<% if (true) { %>x<% } %>\r\n").unwrap().render(&P).unwrap(), "x");
    }
}
