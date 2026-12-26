//! Parser for the declarative files of the control panel (`.aspx`, `.ascx`, `.master`) and a small XML reader for
//! `Web.config` / `Web.sitemap`. The files are the operator's own, read at run time, and untrusted: every limit is
//! enforced and nothing is executed.
//!
//! ASP.NET: the page parser (`TemplateParser`, `ControlBuilder`): `<%@ %>` directives, `<%-- --%>` comments, `<% %>`,
//! `<%= %>`, `<%# %>`, `<%$ %>` blocks and tags with `runat="server"`. Whitespace-only literals are dropped inside
//! controls whose builder does not allow them (`HtmlHead`).

use std::fmt;

pub const MAX_FILE: usize = 1 << 20;
pub const MAX_DEPTH: usize = 64;
pub const MAX_NODES: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(m: impl Into<String>) -> Result<T, ParseError> {
    Err(ParseError(m.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeKind {
    /// `<% statement %>`
    Stmt,
    /// `<%= expression %>`
    Expr,
    /// `<%# data binding %>`
    Bind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Text(String),
    Code(CodeKind, String),
    Directive(String, Vec<(String, String)>),
    Element(Element),
}

/// A tag with `runat="server"` (or one the page parser turns into a control).
#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    /// As written (`asp:Panel`, `form`).
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}


struct P<'a> {
    s: &'a str,
    pos: usize,
    nodes: usize,
}

/// Parses a page, control or master file.
pub fn parse(src: &str) -> Result<Vec<Node>, ParseError> {
    if src.len() > MAX_FILE {
        return err("file too large");
    }
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut p = P { s: src, pos: 0, nodes: 0 };
    let nodes = p.children(None, 0, false)?;
    Ok(nodes)
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-' | '.')
}

impl<'a> P<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.pos..]
    }

    fn bump(&mut self) -> Result<(), ParseError> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return err("too many nodes");
        }
        Ok(())
    }

    /// Parses until the closing tag of `until` (consumed) or the end of the input.
    fn children(&mut self, until: Option<&str>, depth: usize, drop_ws: bool) -> Result<Vec<Node>, ParseError> {
        if depth > MAX_DEPTH {
            return err("nesting too deep");
        }
        let mut out: Vec<Node> = Vec::new();
        let mut text = String::new();
        // same-name non-server tags nested in a server tag of that name (`<div runat=server><div></div></div>`)
        let mut nested = 0usize;
        // a run of literals between two controls is dropped in a `head` only when it is all whitespace (code blocks count as content)
        let mut run_nonws = false;
        let flush = |text: &mut String, out: &mut Vec<Node>, drop_ws: bool, run_nonws: &mut bool| {
            if text.is_empty() {
                return;
            }
            if !text.trim().is_empty() {
                *run_nonws = true;
            }
            if !(drop_ws && !*run_nonws) {
                out.push(Node::Text(std::mem::take(text)));
            } else {
                text.clear();
            }
        };
        loop {
            let rest = self.rest();
            let Some(i) = rest.find('<') else {
                text.push_str(rest);
                self.pos = self.s.len();
                if until.is_some() {
                    return err("unclosed tag");
                }
                flush(&mut text, &mut out, drop_ws, &mut run_nonws);
                drop_ws_between_stmts(&mut out, until);
                return Ok(out);
            };
            text.push_str(&rest[..i]);
            self.pos += i;
            let rest = self.rest();
            self.bump()?;
            if rest.starts_with("<%--") {
                let Some(e) = rest.find("--%>") else { return err("unterminated comment") };
                self.pos += e + 4;
            } else if rest.starts_with("<%") {
                // a directive's attribute values may hold `<%$ ... %>`: the end is the first `%>` outside quotes
                let end = if rest.starts_with("<%@") { directive_end(rest) } else { rest.find("%>") };
                let Some(e) = end else { return err("unterminated code block") };
                let body = &rest[2..e];
                self.pos += e + 2;
                flush(&mut text, &mut out, drop_ws, &mut run_nonws);
                run_nonws = false;
                if let Some(d) = body.strip_prefix('@') {
                    out.push(parse_directive(d)?);
                } else if let Some(b) = body.trim_start().strip_prefix('=') {
                    out.push(Node::Code(CodeKind::Expr, b.to_owned()));
                } else if let Some(b) = body.strip_prefix('#') {
                    out.push(Node::Code(CodeKind::Bind, b.to_owned()));
                } else {
                    out.push(Node::Code(CodeKind::Stmt, body.to_owned()));
                }
            } else if let Some(r) = rest.strip_prefix("</") {
                let name_len = r.find(|c: char| !is_name_char(c)).unwrap_or(r.len());
                let name = &r[..name_len];
                let Some(close) = r.find('>') else { return err("unterminated tag") };
                match until {
                    Some(u) if name.eq_ignore_ascii_case(u) => {
                        if nested == 0 {
                            self.pos += 2 + close + 1;
                            flush(&mut text, &mut out, drop_ws, &mut run_nonws);
                            drop_ws_between_stmts(&mut out, until);
                            return Ok(out);
                        }
                        nested -= 1;
                    }
                    _ => {}
                }
                text.push_str(&rest[..2 + close + 1]);
                self.pos += 2 + close + 1;
            } else if rest.starts_with("<!--") {
                let Some(e) = rest.find("-->") else { return err("unterminated comment") };
                text.push_str(&rest[..e + 3]);
                self.pos += e + 3;
            } else if rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
                let (tag, attrs, len, self_closing) = scan_tag(rest)?;
                // a prefixed tag inside a prefixed server control is one of its child elements (`<ecp:ListView><Columns><ecp:ColumnHeader/>`)
                let server = attrs.iter().any(|(k, v)| k.eq_ignore_ascii_case("runat") && v.eq_ignore_ascii_case("server"))
                    || (tag.contains(':') && until.is_some_and(|u| u.contains(':') || is_property_element(u)))
                    // template and collection properties of a control (`<Sections>`, `<Content>`, `<RoleGroups>`, `<ContentTemplate>`)
                    || (until.is_some_and(|u| u.contains(':') && !u.eq_ignore_ascii_case("asp:content")) && is_property_element(&tag));
                let head_child = drop_ws && matches!(tag.to_ascii_lowercase().as_str(), "meta" | "title") && !rest[..len].contains("<%");
                if server || head_child {
                    flush(&mut text, &mut out, drop_ws, &mut run_nonws);
                    self.pos += len;
                    let attrs: Vec<_> = attrs.into_iter().filter(|(k, _)| !k.eq_ignore_ascii_case("runat")).collect();
                    let children = if self_closing || (head_child && tag.eq_ignore_ascii_case("meta")) {
                        Vec::new()
                    } else {
                        let ws = tag.eq_ignore_ascii_case("head");
                        self.children(Some(&tag), depth + 1, ws)?
                    };
                    out.push(Node::Element(Element { tag, attrs, children }));
                    run_nonws = false;
                } else {
                    // a plain tag: literal text, but its attribute values may hold code blocks
                    if until.is_some_and(|u| u.eq_ignore_ascii_case(&tag)) && !self_closing {
                        nested += 1;
                    }
                    if rest[..len].contains("<%") {
                        let inner = &rest[..len];
                        // split the tag text into literal and code parts
                        for part in split_code(inner)? {
                            match part {
                                Node::Text(t) => text.push_str(&t),
                                other => {
                                    flush(&mut text, &mut out, drop_ws, &mut run_nonws);
                                    run_nonws = false;
                                    out.push(other);
                                }
                            }
                        }
                    } else {
                        text.push_str(&rest[..len]);
                    }
                    self.pos += len;
                }
            } else {
                text.push('<');
                self.pos += 1;
            }
        }
    }
}

/// Child elements of the property pages' controls that name a property (`ParseChildren`): `Sections`, `Content`, `RoleGroups`...
fn is_property_element(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "sections" | "values" | "scripts" | "content" | "groups" | "listview" | "filterparameters" | "rolegroups" | "contenttemplate" | "firstnametemplate" | "initialtemplate" | "lastnametemplate" | "streettemplate" | "citytemplate" | "stateprovincetemplate" | "zippostaltemplate" | "countrytemplate" | "panels"
    )
}

/// ASP.NET leaves out a literal of only white space right after a directive or statement block (lab capture of
/// `default.aspx`: nothing between `RenderTitleBar()` and `RenderMiddleNav()`, none before `</form>` after the last block).
fn is_block(n: &Node) -> bool {
    matches!(n, Node::Code(CodeKind::Stmt, _) | Node::Directive(..))
}

fn drop_ws_between_stmts(out: &mut Vec<Node>, until: Option<&str>) {
    // lab (`Security/JunkEmail.ascx`: a server comment, a line break, then the `Control` directive; its slab renders nothing in front of
    // the first control): the line break in front of the first directive of a file is not rendered
    if until.is_none() && out.len() > 1 && matches!(&out[0], Node::Text(t) if t.trim().is_empty()) && matches!(&out[1], Node::Directive(..)) {
        out.remove(0);
    }
    let mut i = 1;
    while i < out.len() {
        if matches!(&out[i], Node::Text(t) if t.trim().is_empty()) && is_block(&out[i - 1]) {
            // lab: the last literal of the form keeps its line break (the indentation is dropped)
            if i + 1 == out.len() && until.is_some_and(|u| u.eq_ignore_ascii_case("form")) {
                out[i] = Node::Text("\r\n".to_owned());
                i += 1;
                continue;
            }
            out.remove(i);
        } else {
            i += 1;
        }
    }
}

/// The literal and code parts of the text of one plain tag.
fn split_code(mut s: &str) -> Result<Vec<Node>, ParseError> {
    let mut out = Vec::new();
    while let Some(i) = s.find("<%") {
        if i > 0 {
            out.push(Node::Text(s[..i].to_owned()));
        }
        let Some(e) = s[i..].find("%>") else { return err("unterminated code block") };
        let body = &s[i + 2..i + e];
        out.push(if let Some(b) = body.trim_start().strip_prefix('=') {
            Node::Code(CodeKind::Expr, b.to_owned())
        } else if let Some(b) = body.strip_prefix('#') {
            Node::Code(CodeKind::Bind, b.to_owned())
        } else {
            Node::Code(CodeKind::Stmt, body.to_owned())
        });
        s = &s[i + e + 2..];
    }
    if !s.is_empty() {
        out.push(Node::Text(s.to_owned()));
    }
    Ok(out)
}

fn parse_directive(body: &str) -> Result<Node, ParseError> {
    let body = body.trim();
    let name_end = body.find(|c: char| c.is_whitespace()).unwrap_or(body.len());
    let name = body[..name_end].to_owned();
    let (attrs, _) = parse_attrs(&body[name_end..])?;
    Ok(Node::Directive(name, attrs))
}

/// Scans `<tag attr="v" ...>` at the start of `s`: (tag, attributes, byte length, self closing). Quotes and `<% %>` blocks
/// inside attribute values may hold `>`.
type Tag = (String, Vec<(String, String)>, usize, bool);

fn scan_tag(s: &str) -> Result<Tag, ParseError> {
    let b = s.as_bytes();
    let name_len = s[1..].find(|c: char| !is_name_char(c)).unwrap_or(s.len() - 1);
    let tag = s[1..1 + name_len].to_owned();
    let mut i = 1 + name_len;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        if s[i..].starts_with("<%") {
            let Some(e) = s[i..].find("%>") else { return err("unterminated code block in tag") };
            i += e + 2;
            continue;
        }
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                    // a stray second quote right after the value (`<td width="5%"">`, `NewSendConnector.aspx`) stays in the literal text of a
                    // plain tag, as the lab's output shows
                    if b.get(i + 1) == Some(&q) {
                        i += 1;
                    }
                }
            }
            None => {
                if c == b'"' || c == b'\'' {
                    quote = Some(c);
                } else if c == b'>' {
                    let inner = &s[1 + name_len..i];
                    let self_closing = inner.trim_end().ends_with('/');
                    let inner = inner.trim_end().trim_end_matches('/');
                    let (attrs, _) = parse_attrs(inner)?;
                    return Ok((tag, attrs, i + 1, self_closing));
                }
            }
        }
        i += 1;
    }
    err("unterminated tag")
}

/// `a="b" c='d' e=f g` -> pairs (a value-less attribute has the empty value).
fn parse_attrs(s: &str) -> Result<(Vec<(String, String)>, usize), ParseError> {
    let mut out = Vec::new();
    let mut rest = s;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let nl = rest.find(|c: char| c == '=' || c.is_whitespace()).unwrap_or(rest.len());
        let name = rest[..nl].to_owned();
        if name.is_empty() {
            return err("bad attribute");
        }
        rest = rest[nl..].trim_start();
        if let Some(r) = rest.strip_prefix('=') {
            let r = r.trim_start();
            let (val, after) = match r.chars().next() {
                Some(q @ ('"' | '\'')) => {
                    let body = &r[1..];
                    // a quote inside a code block does not end the value
                    let mut i = 0;
                    let bb = body.as_bytes();
                    loop {
                        if i >= bb.len() {
                            return err("unterminated attribute value");
                        }
                        if body[i..].starts_with("<%") {
                            let Some(e) = body[i..].find("%>") else { return err("unterminated code block") };
                            i += e + 2;
                            continue;
                        }
                        if bb[i] == q as u8 {
                            break;
                        }
                        i += 1;
                    }
                    (body[..i].to_owned(), &body[i + 1..])
                }
                _ => {
                    let e = r.find(char::is_whitespace).unwrap_or(r.len());
                    (r[..e].to_owned(), &r[e..])
                }
            };
            out.push((name, val));
            rest = after;
        } else {
            out.push((name, String::new()));
        }
        if out.len() > 256 {
            return err("too many attributes");
        }
    }
    Ok((out, 0))
}

// ---- XML (Web.config, Web.sitemap) -------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Xml {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Xml>,
}

impl Xml {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn child(&self, name: &str) -> Option<&Xml> {
        self.children.iter().find(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub fn path(&self, p: &str) -> Option<&Xml> {
        let mut cur = self;
        for seg in p.split('/') {
            cur = cur.child(seg)?;
        }
        Some(cur)
    }
}

pub fn parse_xml(src: &str) -> Result<Xml, ParseError> {
    if src.len() > MAX_FILE {
        return err("file too large");
    }
    let mut s = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut stack: Vec<Xml> = vec![Xml::default()];
    let mut count = 0usize;
    while let Some(i) = s.find('<') {
        s = &s[i..];
        count += 1;
        if count > MAX_NODES {
            return err("too many nodes");
        }
        if let Some(r) = s.strip_prefix("<!--") {
            let Some(e) = r.find("-->") else { return err("unterminated comment") };
            s = &r[e + 3..];
        } else if s.starts_with("<?") || s.starts_with("<!") {
            let Some(e) = s.find('>') else { return err("unterminated declaration") };
            s = &s[e + 1..];
        } else if let Some(r) = s.strip_prefix("</") {
            let Some(e) = r.find('>') else { return err("unterminated tag") };
            s = &r[e + 1..];
            if stack.len() < 2 {
                return err("unbalanced end tag");
            }
            let done = stack.pop().unwrap_or_default();
            if let Some(p) = stack.last_mut() {
                p.children.push(done);
            }
        } else {
            let (tag, attrs, len, selfc) = scan_tag(s)?;
            s = &s[len..];
            let node = Xml { name: tag, attrs, children: Vec::new() };
            if selfc {
                if let Some(p) = stack.last_mut() {
                    p.children.push(node);
                }
            } else {
                if stack.len() > MAX_DEPTH {
                    return err("nesting too deep");
                }
                stack.push(node);
            }
        }
    }
    if stack.len() != 1 {
        return err("unclosed element");
    }
    let mut root = stack.pop().unwrap_or_default();
    root.children.pop().map_or_else(|| err("empty document"), Ok)
}

#[cfg(test)]
impl Element {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// Index of the `%>` that closes a `<%@ ... %>` directive: quoted values (which may contain `<%$ ... %>`) are skipped.
fn directive_end(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 3;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(q), c) if c == q => quote = None,
            (None, c @ (b'"' | b'\'')) => quote = Some(c),
            (None, b'%') if b.get(i + 1) == Some(&b'>') => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_server_tags_code_and_comments() {
        let n = parse("<%@ Page Language=\"C#\" %>\n<html dir=\"<%= x %>\"><%-- gone --%><asp:Panel runat=\"server\" id=\"p\"><div>a</div></asp:Panel></html>").unwrap();
        assert!(matches!(&n[0], Node::Directive(d, a) if d == "Page" && a[0].0 == "Language"));
        assert!(n.iter().any(|x| matches!(x, Node::Code(CodeKind::Expr, _))));
        let el = n.iter().find_map(|x| if let Node::Element(e) = x { Some(e) } else { None }).unwrap();
        assert_eq!(el.tag, "asp:Panel");
        assert_eq!(el.attr("ID"), Some("p"));
        assert_eq!(el.children, vec![Node::Text("<div>a</div>".into())]);
    }

    #[test]
    fn nested_same_name_tags() {
        let n = parse("<div runat=\"server\" id=\"a\"><div>x</div></div>tail").unwrap();
        let el = match &n[0] { Node::Element(e) => e, _ => panic!() };
        assert_eq!(el.children, vec![Node::Text("<div>x</div>".into())]);
        assert_eq!(n[1], Node::Text("tail".into()));
    }

    #[test]
    fn limits_and_malformed_input_are_errors() {
        assert!(parse("<asp:Panel runat=\"server\">").is_err());
        assert!(parse("<%").is_err());
        assert!(parse(&"<div runat=\"server\">".repeat(100)).is_err());
        assert!(parse(&"a".repeat(MAX_FILE + 1)).is_err());
        assert!(parse("<a b=\"c").is_err());
    }

    #[test]
    fn xml_reader() {
        let x = parse_xml("<?xml version=\"1.0\"?><a><!-- c --><b k=\"v\"><c/></b></a>").unwrap();
        assert_eq!(x.path("b").unwrap().attr("k"), Some("v"));
        assert!(x.path("b/c").is_some());
        assert!(parse_xml("<a><b></a>").is_err());
    }
}
