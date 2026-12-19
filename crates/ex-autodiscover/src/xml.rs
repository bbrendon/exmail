//! Minimal namespace-aware XML tree for small request documents, plus an escaping writer.

use quick_xml::{
    NsReader,
    events::Event,
    name::ResolveResult,
};

/// Parsed element: namespace URI, local name, child elements and concatenated text.
#[derive(Debug, Default, Clone)]
pub struct Element {
    pub ns: String,
    pub name: String,
    /// The element's own default-namespace declaration (`xmlns="..."`), if any. Autodiscover POX
    /// provider selection looks at this, not at the resolved namespace.
    pub xmlns_attr: Option<String>,
    pub children: Vec<Element>,
    pub text: String,
}

impl Element {
    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }
    pub fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
    pub fn path(&self, names: &[&str]) -> Option<&Element> {
        names.iter().try_fold(self, |e, n| e.child(n))
    }
    pub fn trimmed(&self) -> &str {
        self.text.trim()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("xml: {0}")]
    Xml(String),
    #[error("document too deep or too large")]
    Limits,
    #[error("DTDs are not allowed")]
    Dtd,
    #[error("no root element")]
    Empty,
}

const MAX_DEPTH: usize = 64;
const MAX_ELEMENTS: usize = 100_000;

/// Parses a whole document into a tree. Rejects DTDs (no entity expansion of any kind).
pub fn parse(input: &[u8]) -> Result<Element, ParseError> {
    let mut reader = NsReader::from_reader(input);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    let mut count = 0usize;
    let mut buf = Vec::new();
    loop {
        let (res, ev) = reader.read_resolved_event_into(&mut buf).map_err(|e| ParseError::Xml(e.to_string()))?;
        match ev {
            Event::Start(ref s) | Event::Empty(ref s) => {
                count += 1;
                if stack.len() >= MAX_DEPTH || count > MAX_ELEMENTS {
                    return Err(ParseError::Limits);
                }
                let ns = match res {
                    ResolveResult::Bound(ns) => ns.as_ref().to_owned(),
                    _ => String::new(),
                };
                let name = s.local_name().as_ref().to_owned();
                let mut xmlns_attr = None;
                for a in s.attributes().with_checks(false).flatten() {
                    if a.key.as_ref() == "xmlns" {
                        xmlns_attr = Some(a.value.clone().into_owned());
                    }
                }
                let el = Element { ns, name, xmlns_attr, ..Default::default() };
                if matches!(ev, Event::Empty(_)) {
                    attach(&mut stack, &mut root, el);
                } else {
                    stack.push(el);
                }
            }
            Event::End(_) => {
                let el = stack.pop().ok_or_else(|| ParseError::Xml("unbalanced end tag".into()))?;
                attach(&mut stack, &mut root, el);
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    let s = t.xml_content(quick_xml::XmlVersion::Implicit1_0);
                    top.text.push_str(&s);
                }
            }
            Event::GeneralRef(r) => {
                if let Some(top) = stack.last_mut() {
                    let name = r.into_inner().into_owned();
                    let c = match name.as_str() {
                        "lt" => '<',
                        "gt" => '>',
                        "amp" => '&',
                        "apos" => '\'',
                        "quot" => '"',
                        n => {
                            let code = n
                                .strip_prefix("#x")
                                .map(|h| u32::from_str_radix(h, 16))
                                .or_else(|| n.strip_prefix('#').map(str::parse))
                                .and_then(Result::ok)
                                .and_then(char::from_u32);
                            code.ok_or_else(|| ParseError::Xml(format!("unknown entity &{n};")))?
                        }
                    };
                    top.text.push(c);
                }
            }
            Event::CData(c) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&c.into_inner());
                }
            }
            Event::DocType(_) => return Err(ParseError::Dtd),
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if !stack.is_empty() {
        return Err(ParseError::Xml("unexpected end of document".into()));
    }
    root.ok_or(ParseError::Empty)
}

fn attach(stack: &mut [Element], root: &mut Option<Element>, el: Element) {
    match stack.last_mut() {
        Some(parent) => parent.children.push(el),
        None => {
            if root.is_none() {
                *root = Some(el);
            }
        }
    }
}

/// Escapes text for element content and attribute values.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            // Characters XML 1.0 cannot carry at all are dropped.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

/// Small indenting writer that produces Exchange-like formatting (2-space indent, UTF-8 declaration).
pub struct Writer {
    out: String,
    stack: Vec<String>,
}

impl Writer {
    pub fn new() -> Self {
        Self { out: String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n"), stack: Vec::new() }
    }
    fn indent(&mut self) {
        for _ in 0..self.stack.len() {
            self.out.push_str("  ");
        }
    }
    pub fn open(&mut self, name: &str) -> &mut Self {
        self.open_attrs(name, &[])
    }
    /// Opens `<name attrs...>`; attribute values are escaped.
    pub fn open_attrs(&mut self, name: &str, attrs: &[(&str, &str)]) -> &mut Self {
        self.indent();
        self.out.push('<');
        self.out.push_str(name);
        for (k, v) in attrs {
            self.out.push_str(&format!(" {k}=\"{}\"", esc(v)));
        }
        self.out.push_str(">\n");
        self.stack.push(name.to_owned());
        self
    }
    pub fn close(&mut self) -> &mut Self {
        let name = self.stack.pop().expect("close without open");
        self.indent();
        self.out.push_str(&format!("</{name}>\n"));
        self
    }
    /// `<name>text</name>`, or `<name />` when text is empty.
    pub fn leaf(&mut self, name: &str, text: &str) -> &mut Self {
        self.leaf_attrs(name, &[], text)
    }
    pub fn leaf_attrs(&mut self, name: &str, attrs: &[(&str, &str)], text: &str) -> &mut Self {
        self.indent();
        self.out.push('<');
        self.out.push_str(name);
        for (k, v) in attrs {
            self.out.push_str(&format!(" {k}=\"{}\"", esc(v)));
        }
        if text.is_empty() {
            self.out.push_str(" />\n");
        } else {
            self.out.push_str(&format!(">{}</{name}>\n", esc(text)));
        }
        self
    }
    pub fn finish(mut self) -> String {
        while !self.stack.is_empty() {
            self.close();
        }
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_namespaces_and_text() {
        let doc = br#"<?xml version="1.0"?><a:Root xmlns:a="urn:a" xmlns="urn:d"><Child>x &amp; y&#33;</Child><a:B/></a:Root>"#;
        let r = parse(doc).unwrap();
        assert_eq!((r.ns.as_str(), r.name.as_str()), ("urn:a", "Root"));
        assert_eq!(r.child("Child").unwrap().ns, "urn:d");
        assert_eq!(r.child("Child").unwrap().text, "x & y!");
        assert!(r.child("B").is_some());
    }

    #[test]
    fn rejects_dtd_and_garbage() {
        assert!(matches!(parse(b"<!DOCTYPE x [<!ENTITY e 'boom'>]><x>&e;</x>"), Err(ParseError::Dtd)));
        assert!(parse(b"<a><b></a>").is_err());
        assert!(parse(b"").is_err());
        let deep = "<a>".repeat(100) + &"</a>".repeat(100);
        assert!(matches!(parse(deep.as_bytes()), Err(ParseError::Limits)));
    }

    #[test]
    fn writer_escapes_and_indents() {
        let mut w = Writer::new();
        w.open_attrs("A", &[("x", "1\"2")]).leaf("B", "<&>").leaf("C", "");
        let s = w.finish();
        assert!(s.contains("<A x=\"1&quot;2\">\n  <B>&lt;&amp;&gt;</B>\n  <C />\n</A>"), "{s}");
    }
}
