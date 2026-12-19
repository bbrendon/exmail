//! A small XML tree for EWS responses (namespaces resolved to local names; lookups are by local name).

use quick_xml::{NsReader, events::Event};

const MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, Default)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
    pub text: String,
    /// Characters XML 1.0 forbids (control characters, references such as `&#x0;`) that were dropped from this
    /// element's text and attributes while parsing; see [`Node::removed_total`].
    pub removed: usize,
}

impl Node {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    /// First child with this local name.
    pub fn c(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
    /// All children with this local name.
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |c| c.name == name)
    }
    /// Trimmed text of the first child with this name (`None` when absent or empty).
    pub fn text_of(&self, name: &str) -> Option<&str> {
        self.c(name).map(|c| c.text.trim()).filter(|t| !t.is_empty())
    }
    pub fn bool_of(&self, name: &str) -> Option<bool> {
        match self.text_of(name)? {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }
    }
    pub fn int_of(&self, name: &str) -> Option<i64> {
        self.text_of(name)?.parse().ok()
    }
    /// Forbidden characters dropped from this element and everything below it.
    pub fn removed_total(&self) -> usize {
        self.removed + self.children.iter().map(Node::removed_total).sum::<usize>()
    }
    pub fn trimmed(&self) -> &str {
        self.text.trim()
    }
    /// First descendant (depth first) with this local name.
    pub fn find(&self, name: &str) -> Option<&Node> {
        for c in &self.children {
            if c.name == name {
                return Some(c);
            }
            if let Some(f) = c.find(name) {
                return Some(f);
            }
        }
        None
    }
    /// All descendants with this local name (not descending into matches).
    pub fn find_all<'a>(&'a self, name: &str, out: &mut Vec<&'a Node>) {
        for c in &self.children {
            if c.name == name {
                out.push(c);
            } else {
                c.find_all(name, out);
            }
        }
    }
}

/// Parses a document; the error text is for logs only.
pub fn parse(data: &[u8]) -> Result<Node, String> {
    let mut reader = NsReader::from_reader(data);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<Node> = Vec::new();
    let mut root: Option<Node> = None;
    loop {
        let ev = reader.read_event().map_err(|e| e.to_string())?;
        match ev {
            Event::Start(e) => {
                if stack.len() >= MAX_DEPTH {
                    return Err("document too deeply nested".into());
                }
                stack.push(make_node(&e)?);
            }
            Event::Empty(e) => {
                let node = make_node(&e)?;
                attach(&mut stack, &mut root, node)?;
            }
            Event::End(_) => {
                let node = stack.pop().ok_or("unbalanced end tag")?;
                attach(&mut stack, &mut root, node)?;
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.removed += push_clean(&mut top.text, &t.xml10_content());
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.removed += push_clean(&mut top.text, &t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                let Some(top) = stack.last_mut() else { continue };
                if r.is_char_ref() {
                    // Exchange can emit references to characters XML 1.0 forbids (`&#x0;`); drop those and count them.
                    match r.resolve_char_ref() {
                        Ok(Some(c)) if xml_char_ok(c) => top.text.push(c),
                        _ => top.removed += 1,
                    }
                } else {
                    match &*r {
                        "lt" => top.text.push('<'),
                        "gt" => top.text.push('>'),
                        "amp" => top.text.push('&'),
                        "quot" => top.text.push('"'),
                        "apos" => top.text.push('\''),
                        _ => {}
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

fn make_node(e: &quick_xml::events::BytesStart<'_>) -> Result<Node, String> {
    let mut node = Node { name: e.local_name().as_ref().to_owned(), ..Default::default() };
    for a in e.attributes() {
        let a = a.map_err(|e| e.to_string())?;
        let key = a.key.as_ref().to_owned();
        if key == "xmlns" || key.starts_with("xmlns:") {
            continue;
        }
        let local = a.key.local_name().as_ref().to_owned();
        let val = match a.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
            Ok(v) => {
                let mut clean = String::with_capacity(v.len());
                node.removed += push_clean(&mut clean, &v);
                clean
            }
            // A reference to a character XML 1.0 forbids (`&#x0;`) makes the library refuse the whole attribute.
            Err(_) => {
                let (v, n) = lenient_attr(&a.value);
                node.removed += n;
                v
            }
        };
        node.attrs.push((local, val));
    }
    Ok(node)
}

/// Whether XML 1.0 allows the character (`Char` production; a surrogate cannot be a `char`).
fn xml_char_ok(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && c != '\u{FFFE}' && c != '\u{FFFF}')
}

/// Appends `s` without the characters XML forbids; returns how many were dropped. Allocates only when there are some.
fn push_clean(out: &mut String, s: &str) -> usize {
    if s.chars().all(xml_char_ok) {
        out.push_str(s);
        return 0;
    }
    let mut n = 0;
    for c in s.chars() {
        if xml_char_ok(c) {
            out.push(c);
        } else {
            n += 1;
        }
    }
    n
}

/// The value of an attribute whose references the library rejected: numeric references to forbidden characters
/// are dropped (and counted), the predefined entities resolved, white space normalised as XML does.
fn lenient_attr(text: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut removed = 0;
    let mut rest: &str = text;
    while let Some(i) = rest.find('&') {
        push_attr_chars(&mut out, &rest[..i], &mut removed);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|e| *e <= 12) else {
            push_attr_chars(&mut out, "&", &mut removed);
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let ch = match name {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            n if n.starts_with('#') => {
                let v = match n.strip_prefix("#x").or_else(|| n.strip_prefix("#X")) {
                    Some(h) => u32::from_str_radix(h, 16).ok(),
                    None => n[1..].parse::<u32>().ok(),
                };
                match v.and_then(char::from_u32).filter(|c| xml_char_ok(*c)) {
                    Some(c) => Some(c),
                    None => {
                        removed += 1;
                        None
                    }
                }
            }
            _ => {
                // An entity we do not know: keep the text as it is.
                push_attr_chars(&mut out, &rest[..=end], &mut removed);
                rest = &rest[end + 1..];
                continue;
            }
        };
        if let Some(c) = ch {
            out.push(c);
        }
        rest = &rest[end + 1..];
    }
    push_attr_chars(&mut out, rest, &mut removed);
    (out, removed)
}

fn push_attr_chars(out: &mut String, s: &str, removed: &mut usize) {
    for c in s.chars() {
        match c {
            '\t' | '\n' | '\r' => out.push(' '),
            c if xml_char_ok(c) => out.push(c),
            _ => *removed += 1,
        }
    }
}

/// Escapes text for element content and attribute values.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if c < ' ' && c != '\t' && c != '\n' && c != '\r' => {}
            c => o.push(c),
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_namespaces_entities_and_lookups() {
        let n = parse(br#"<?xml version="1.0"?><a:r xmlns:a="u" xmlns="v"><a:x Id="1&amp;2">h&lt;i&#65;&#1;</a:x><y><z>1</z><z>2</z></y><b>true</b></a:r>"#).unwrap();
        assert_eq!(n.name, "r");
        assert_eq!(n.c("x").unwrap().attr("Id"), Some("1&2"));
        assert_eq!(n.c("x").unwrap().text, "h<iA");
        assert_eq!(n.find("y").unwrap().all("z").count(), 2);
        assert_eq!(n.bool_of("b"), Some(true));
        assert!(parse(b"<a><b></a>").is_err());
        assert!(parse(b"<!DOCTYPE x><a/>").is_err());
        assert_eq!(esc("a<&\"\u{1}"), "a&lt;&amp;&quot;");
    }

    #[test]
    fn forbidden_characters_are_dropped_and_counted_in_text_and_attributes() {
        // The failure seen against a real a reference to U+0000 inside an attribute value.
        let n = parse(b"<r><a b=\"x&#x0;y&amp;z&#x9;&#65;\">t&#x1F;&#xB;&#0;u&#xD;&#10;&#x41;\x01v</a><c d=\"&#x1F;\" e=\"&bogus;&#x110000;&#xD800;\"/></r>").unwrap();
        let a = n.c("a").unwrap();
        assert_eq!(a.attr("b"), Some("xy&z\tA"));
        assert_eq!(a.text, "tu\r\nAv");
        assert_eq!(a.removed, 4 + 1);
        assert_eq!(n.c("c").unwrap().attr("d"), Some(""));
        assert_eq!(n.c("c").unwrap().attr("e"), Some("&bogus;"));
        assert_eq!(n.removed_total(), 5 + 1 + 2);
        // Base64 and ordinary text are untouched and cost nothing.
        let n = parse(b"<a>QUJD+/==\r\nREVG</a>").unwrap();
        assert_eq!((n.text.as_str(), n.removed_total()), ("QUJD+/==\nREVG", 0));
    }
}
