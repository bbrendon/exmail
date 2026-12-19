//! Minimal namespace-aware XML tree (read with quick-xml's `NsReader`) and an escaping writer.
//!
//! Requests are parsed into a small tree so handlers can be tolerant about element order and prefixes while
//! still being strict about namespaces. Responses are written with `quick_xml::Writer`, in XSD order.

use quick_xml::{
    NsReader, Writer,
    events::{BytesEnd, BytesStart, BytesText, Event},
    name::ResolveResult,
};

pub const NS_SOAP: &str = "http://schemas.xmlsoap.org/soap/envelope/";
pub const NS_M: &str = "http://schemas.microsoft.com/exchange/services/2006/messages";
pub const NS_T: &str = "http://schemas.microsoft.com/exchange/services/2006/types";
pub const NS_E: &str = "http://schemas.microsoft.com/exchange/services/2006/errors";

const MAX_DEPTH: usize = 64;
const MAX_NODES: usize = 2_000_000;

#[derive(Debug, Clone, Default)]
pub struct Node {
    pub ns: String,
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
    pub text: String,
}

impl Node {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    pub fn attr_bool(&self, name: &str) -> Option<bool> {
        self.attr(name).and_then(parse_bool)
    }
    /// First child with the given namespace and local name.
    pub fn child(&self, ns: &str, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name && c.ns == ns)
    }
    pub fn t(&self, name: &str) -> Option<&Node> {
        self.child(NS_T, name)
    }
    pub fn m(&self, name: &str) -> Option<&Node> {
        self.child(NS_M, name)
    }
    pub fn all<'a>(&'a self, ns: &'a str, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |c| c.name == name && c.ns == ns)
    }
    pub fn text_of(&self, ns: &str, name: &str) -> Option<&str> {
        self.child(ns, name).map(|c| c.text.trim())
    }
    pub fn t_text(&self, name: &str) -> Option<&str> {
        self.text_of(NS_T, name)
    }
    pub fn trimmed(&self) -> &str {
        self.text.trim()
    }
}

pub fn parse_bool(s: &str) -> Option<bool> {
    match s.trim() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// Parses a document. Errors are human-readable and end up in `ErrorSchemaValidation` faults.
pub fn parse(data: &[u8]) -> Result<Node, String> {
    let mut reader = NsReader::from_reader(data);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<Node> = Vec::new();
    let mut root: Option<Node> = None;
    let mut count = 0usize;
    loop {
        let (res, ev) = reader.read_resolved_event().map_err(|e| e.to_string())?;
        match ev {
            Event::Start(e) => {
                count += 1;
                if count > MAX_NODES || stack.len() >= MAX_DEPTH {
                    return Err("document too large or too deeply nested".into());
                }
                stack.push(make_node(&res, &e)?);
            }
            Event::Empty(e) => {
                count += 1;
                if count > MAX_NODES || stack.len() >= MAX_DEPTH {
                    return Err("document too large or too deeply nested".into());
                }
                let node = make_node(&res, &e)?;
                attach(&mut stack, &mut root, node)?;
            }
            Event::End(_) => {
                let node = stack.pop().ok_or("unbalanced end tag")?;
                attach(&mut stack, &mut root, node)?;
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.xml10_content());
                } else if !t.xml10_content().trim().is_empty() {
                    return Err("text outside the root element".into());
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                let Some(top) = stack.last_mut() else { continue };
                if r.is_char_ref() {
                    match r.resolve_char_ref().map_err(|e| e.to_string())? {
                        Some(c) => top.text.push(c),
                        None => return Err("bad character reference".into()),
                    }
                } else {
                    match &*r {
                        "lt" => top.text.push('<'),
                        "gt" => top.text.push('>'),
                        "amp" => top.text.push('&'),
                        "quot" => top.text.push('"'),
                        "apos" => top.text.push('\''),
                        other => return Err(format!("unknown entity &{other};")),
                    }
                }
            }
            Event::DocType(_) => return Err("DTDs are not allowed".into()),
            Event::Eof => break,
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err("unexpected end of document".into());
    }
    root.ok_or_else(|| "empty document".to_string())
}

fn attach(stack: &mut [Node], root: &mut Option<Node>, node: Node) -> Result<(), String> {
    match stack.last_mut() {
        Some(parent) => parent.children.push(node),
        None => {
            if root.is_some() {
                return Err("multiple root elements".into());
            }
            *root = Some(node);
        }
    }
    Ok(())
}

fn make_node(res: &ResolveResult<'_>, e: &BytesStart<'_>) -> Result<Node, String> {
    let ns = match res {
        ResolveResult::Bound(n) => n.as_ref().to_owned(),
        ResolveResult::Unbound => String::new(),
        ResolveResult::Unknown(p) => return Err(format!("unbound namespace prefix {p}")),
    };
    let mut node = Node { ns, name: e.local_name().as_ref().to_owned(), ..Default::default() };
    for a in e.attributes() {
        let a = a.map_err(|e| e.to_string())?;
        let key = a.key.as_ref();
        if key == "xmlns" || key.starts_with("xmlns:") {
            continue;
        }
        let local = a.key.local_name().as_ref().to_owned();
        let val = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|e| e.to_string())?.into_owned();
        node.attrs.push((local, val));
    }
    Ok(node)
}

/// Streaming XML writer producing UTF-8.
pub struct Out {
    w: Writer<Vec<u8>>,
}

impl Default for Out {
    fn default() -> Self {
        Self::new()
    }
}

fn clean(s: &str) -> std::borrow::Cow<'_, str> {
    // XML 1.0 forbids most control characters even as references; drop them.
    if s.chars().all(|c| c >= ' ' || c == '\t' || c == '\n' || c == '\r') {
        std::borrow::Cow::Borrowed(s)
    } else {
        std::borrow::Cow::Owned(s.chars().filter(|&c| c >= ' ' || c == '\t' || c == '\n' || c == '\r').collect())
    }
}

impl Out {
    pub fn new() -> Self {
        Self { w: Writer::new(Vec::new()) }
    }
    pub fn start(&mut self, name: &str, attrs: &[(&str, &str)]) {
        let mut e = BytesStart::new(name);
        for (k, v) in attrs {
            e.push_attribute((*k, clean(v).as_ref()));
        }
        let _ = self.w.write_event(Event::Start(e));
    }
    pub fn empty(&mut self, name: &str, attrs: &[(&str, &str)]) {
        let mut e = BytesStart::new(name);
        for (k, v) in attrs {
            e.push_attribute((*k, clean(v).as_ref()));
        }
        let _ = self.w.write_event(Event::Empty(e));
    }
    pub fn end(&mut self, name: &str) {
        let _ = self.w.write_event(Event::End(BytesEnd::new(name)));
    }
    pub fn text(&mut self, text: &str) {
        // Exchange (.NET XmlWriter) writes a carriage return in text as `&#xD;`; a parser would otherwise fold it.
        let cleaned = clean(text);
        if cleaned.contains('\r') {
            let escaped = quick_xml::escape::escape(&*cleaned).replace('\r', "&#xD;");
            let _ = self.w.write_event(Event::Text(BytesText::from_escaped(escaped)));
        } else {
            let _ = self.w.write_event(Event::Text(BytesText::new(&cleaned)));
        }
    }
    /// `<name>text</name>`
    pub fn el(&mut self, name: &str, text: &str) {
        self.start(name, &[]);
        self.text(text);
        self.end(name);
    }
    pub fn el_attrs(&mut self, name: &str, attrs: &[(&str, &str)], text: &str) {
        self.start(name, attrs);
        self.text(text);
        self.end(name);
    }
    pub fn bool_el(&mut self, name: &str, v: bool) {
        self.el(name, if v { "true" } else { "false" });
    }
    /// Writes pre-serialised XML verbatim (must be well-formed).
    pub fn raw(&mut self, xml: &str) {
        let _ = std::io::Write::write_all(self.w.get_mut(), xml.as_bytes());
    }
    pub fn finish(self) -> String {
        String::from_utf8(self.w.into_inner()).unwrap_or_default()
    }
}
