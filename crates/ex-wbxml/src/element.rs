use crate::Tag;
use std::fmt::Write as _;

/// One element of an ActiveSync document: a tag with optional text or opaque payload and child elements.
///
/// ActiveSync elements carry either text, opaque bytes or children; the codec also tolerates a mix
/// (text and opaque come first when encoding).
#[derive(Clone, PartialEq, Eq)]
pub struct Element {
    pub tag: Tag,
    pub text: Option<String>,
    pub opaque: Option<Vec<u8>>,
    /// Encode `opaque` as an inline string (`STR_I`) instead of `OPAQUE`: raw bytes that are not
    /// necessarily UTF-8, such as a MIME body.
    pub inline: bool,
    pub children: Vec<Element>,
}

impl Element {
    /// An element without content (encoded as a bare tag).
    pub fn new(tag: Tag) -> Self {
        Element { tag, text: None, opaque: None, inline: false, children: Vec::new() }
    }

    /// An element with text content.
    pub fn text(tag: Tag, text: impl ToString) -> Self {
        Element { text: Some(text.to_string()), ..Element::new(tag) }
    }

    /// An element with an opaque binary payload (`OPAQUE` in WBXML).
    pub fn opaque(tag: Tag, bytes: impl Into<Vec<u8>>) -> Self {
        Element { opaque: Some(bytes.into()), ..Element::new(tag) }
    }

    /// An element whose raw bytes go on the wire as an inline string (`STR_I`), not `OPAQUE`.
    pub fn inline_bytes(tag: Tag, bytes: impl Into<Vec<u8>>) -> Self {
        Element { opaque: Some(bytes.into()), inline: true, ..Element::new(tag) }
    }

    /// Builder: appends a child.
    #[must_use]
    pub fn with(mut self, child: Element) -> Self {
        self.children.push(child);
        self
    }

    /// Builder: appends a child if present.
    #[must_use]
    pub fn with_opt(mut self, child: Option<Element>) -> Self {
        self.children.extend(child);
        self
    }

    /// Builder: appends all children.
    #[must_use]
    pub fn with_all(mut self, children: impl IntoIterator<Item = Element>) -> Self {
        self.children.extend(children);
        self
    }

    pub fn push(&mut self, child: Element) {
        self.children.push(child);
    }

    /// First direct child with this tag.
    pub fn find(&self, tag: Tag) -> Option<&Element> {
        self.children.iter().find(|c| c.tag == tag)
    }

    /// All direct children with this tag.
    pub fn find_all(&self, tag: Tag) -> impl Iterator<Item = &Element> {
        self.children.iter().filter(move |c| c.tag == tag)
    }

    /// Follows a chain of first-matching children.
    pub fn path(&self, tags: &[Tag]) -> Option<&Element> {
        tags.iter().try_fold(self, |e, t| e.find(*t))
    }

    pub fn has(&self, tag: Tag) -> bool {
        self.find(tag).is_some()
    }

    /// The element's text, or `None` if it has none (an empty element has no text).
    pub fn as_str(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// Text of a direct child.
    pub fn text_of(&self, tag: Tag) -> Option<&str> {
        self.find(tag).and_then(Element::as_str)
    }

    /// Integer value of the element's text (surrounding whitespace ignored).
    pub fn as_i64(&self) -> Option<i64> {
        self.text.as_deref().and_then(|t| t.trim().parse().ok())
    }

    pub fn int_of(&self, tag: Tag) -> Option<i64> {
        self.find(tag).and_then(Element::as_i64)
    }

    /// Payload bytes: the opaque payload, or the text's UTF-8 bytes.
    pub fn bytes(&self) -> Option<&[u8]> {
        self.opaque.as_deref().or_else(|| self.text.as_deref().map(str::as_bytes))
    }

    /// Debug rendering as indented XML (not for the wire).
    pub fn to_xml(&self) -> String {
        let mut out = String::new();
        self.write_xml(&mut out, 0, true);
        out
    }

    fn write_xml(&self, out: &mut String, depth: usize, show_ns: bool) {
        let indent = "  ".repeat(depth.min(64));
        let name = self.tag.name().map(str::to_owned).unwrap_or_else(|| format!("tag_{}_{}", self.tag.page, self.tag.token));
        let _ = write!(out, "{indent}<{name}");
        if show_ns
            && let Some(ns) = self.tag.namespace() {
                let _ = write!(out, " xmlns=\"{ns}\"");
            }
        if self.text.is_none() && self.opaque.is_none() && self.children.is_empty() {
            out.push_str("/>\n");
            return;
        }
        out.push('>');
        if let Some(t) = &self.text {
            out.push_str(&xml_escape(t));
        }
        if let Some(o) = &self.opaque {
            let _ = write!(out, "[{} {} bytes]", if self.inline { "inline" } else { "opaque" }, o.len());
        }
        if !self.children.is_empty() {
            out.push('\n');
            for c in &self.children {
                c.write_xml(out, depth + 1, c.tag.page != self.tag.page);
            }
            out.push_str(&indent);
        }
        let _ = writeln!(out, "</{name}>");
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

impl std::fmt::Debug for Element {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_xml())
    }
}
