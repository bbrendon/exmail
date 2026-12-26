//! `System.Web.UI.HtmlTextWriter` as the control panel's pages use it (lab: `analysis/raw/ecp-captures/p-admin.body`).
//!
//! `\r\n` line ends, one tab per indent level written lazily at the first write after a `WriteLine`, begin/end tags by
//! tag kind (block: line break and indent; inline: none; non-closing: ` />`), attributes in insertion order with the
//! `style` attribute last, attribute values encoded the way the lab's pages show them (space as `&#32;`).

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Block,
    Inline,
    NonClosing,
}

/// `HtmlTextWriter`'s tag table.
fn kind_of(tag: &str) -> Kind {
    match tag.to_ascii_lowercase().as_str() {
        "area" | "base" | "basefont" | "bgsound" | "col" | "embed" | "frame" | "hr" | "img" | "input" | "isindex" | "link" | "meta" | "br" => {
            Kind::NonClosing
        }
        "address" | "blockquote" | "body" | "center" | "colgroup" | "dir" | "div" | "dl" | "fieldset" | "form" | "frameset" | "h1" | "h2" | "h3"
        | "h4" | "h5" | "h6" | "head" | "html" | "map" | "marquee" | "menu" | "noframes" | "noscript" | "ol" | "script" | "style" | "table"
        | "select" | "tbody" | "tfoot" | "thead" | "title" | "tr" | "ul" => Kind::Block,
        _ => Kind::Inline,
    }
}

#[derive(Default)]
pub struct Writer {
    out: String,
    indent: usize,
    tabs_pending: bool,
    attrs: Vec<(String, String, bool)>,
    styles: Vec<(String, String)>,
    stack: Vec<String>,
    /// `TagWriter` is `HtmlTextWriter`, not `Html32TextWriter`.
    uplevel: bool,
    collapsed: bool,
}

/// Attribute value encoding of the lab's pages (`AntiXssEncoder`-like: space becomes `&#32;`).
pub fn encode_attr(v: &str) -> String {
    let mut o = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            ' ' => o.push_str("&#32;"),
            '"' => o.push_str("&quot;"),
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '\'' => o.push_str("&#39;"),
            // lab (Contacts.ascx wraps `vm-SimpleSearchFields` over two lines): `&#13;&#10;`
            c if (c as u32) < 32 => o.push_str(&format!("&#{};", c as u32)),
            _ => o.push(c),
        }
    }
    o
}

/// `HttpUtility.HtmlEncode`.
pub fn html_encode(v: &str) -> String {
    let mut o = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            '"' => o.push_str("&quot;"),
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '\'' => o.push_str("&#39;"),
            c if (c as u32) >= 160 && (c as u32) < 256 => o.push_str(&format!("&#{};", c as u32)),
            _ => o.push(c),
        }
    }
    o
}

impl Writer {
    #[cfg(test)]
    pub fn new() -> Self {
        Writer::default()
    }

    /// The writer of the request's browser.
    pub fn for_browser(uplevel: bool) -> Self {
        Writer { uplevel, ..Writer::default() }
    }

    /// A style `Html32TextWriter` leaves out.
    pub fn add_style_up(&mut self, name: &str, value: &str) {
        if self.uplevel {
            self.add_style(name, value);
        }
    }

    /// `WebControl.Width`: a style; `Html32TextWriter` writes it as the attribute (`OnStyleAttributeRender`).
    pub fn add_width(&mut self, value: &str) {
        if self.uplevel {
            self.add_style("width", value);
        } else {
            self.add_attr("width", value);
        }
    }

    /// The size of a `ListView` (100% by its constructor; a page sets `Height=""` to leave it out) with `overflow:hidden`:
    /// all styles `Html32TextWriter` leaves out on a `div`.
    pub fn list_view_size(&mut self, height: Option<&str>) {
        if !self.uplevel {
            return;
        }
        self.add_style("overflow", "hidden");
        let height = height.unwrap_or("100%");
        if !height.is_empty() {
            self.add_style("height", height);
        }
        self.add_style("width", "100%");
    }

    /// `WebControl.BorderWidth` 0: a style; the attribute `border` from `Html32TextWriter`.
    pub fn add_no_border(&mut self) {
        if self.uplevel {
            self.add_style("border-width", "0px");
        } else {
            self.add_attr("border", "0");
        }
    }

    /// `TableStyle.AddAttributesToRender` with `CellSpacing` 0: a style `Html32TextWriter` leaves out.
    pub fn collapse(&mut self) {
        if self.uplevel {
            self.collapsed = true;
        }
    }

    pub fn finish(self) -> String {
        self.out
    }

    fn tabs(&mut self) {
        if self.tabs_pending {
            for _ in 0..self.indent {
                self.out.push('\t');
            }
            self.tabs_pending = false;
        }
    }

    /// `Write(string)`: tabs first when at the start of a line.
    pub fn write(&mut self, s: &str) {
        self.tabs();
        self.out.push_str(s);
    }

    /// `WriteLine()`: no tabs for the line that ends here.
    pub fn write_line(&mut self) {
        self.out.push_str("\r\n");
        self.tabs_pending = true;
    }

    /// `Response.Output.Write`: bypasses the writer's tab handling (code blocks of a page write to the response).
    pub fn write_direct(&mut self, s: &str) {
        self.out.push_str(s);
    }

    /// Length of the output so far, a place `insert` can fill later.
    pub fn len(&self) -> usize {
        self.out.len()
    }

    /// What was written from `from` on.
    pub fn since(&self, from: usize) -> &str {
        &self.out[from..]
    }

    /// Puts `s` at `at`, a place taken with `len`.
    pub fn insert(&mut self, at: usize, s: &str) {
        self.out.insert_str(at, s);
    }

    pub fn indent(&mut self, by: isize) {
        self.indent = (self.indent as isize + by).max(0) as usize;
    }

    pub fn add_attr(&mut self, name: &str, value: &str) {
        self.attrs.push((name.to_owned(), value.to_owned(), true));
    }

    /// An attribute whose value is written as is (`href`, `src`: `WriteUrlEncoded` in the framework).
    /// `AddStyleAttribute`: the styles are written in one `style` attribute after the others.
    pub fn add_style(&mut self, name: &str, value: &str) {
        self.styles.push((name.to_owned(), value.to_owned()));
    }

    pub fn add_attr_raw(&mut self, name: &str, value: &str) {
        self.attrs.push((name.to_owned(), value.to_owned(), false));
    }


    fn attr_text(&mut self) -> String {
        let mut s = String::new();
        for (k, v, enc) in std::mem::take(&mut self.attrs) {
            s.push(' ');
            s.push_str(&k);
            s.push_str("=\"");
            s.push_str(&if enc { encode_attr(&v) } else { v });
            s.push('"');
        }
        let mut styles = std::mem::take(&mut self.styles);
        // `TableStyle` adds it after the styles of the base class
        if std::mem::take(&mut self.collapsed) {
            styles.push(("border-collapse".to_owned(), "collapse".to_owned()));
        }
        if !styles.is_empty() {
            s.push_str(" style=\"");
            for (k, v) in styles {
                s.push_str(&k);
                s.push(':');
                s.push_str(&v);
                s.push(';');
            }
            s.push('"');
        }
        s
    }

    /// `WriteBeginTag` + attributes + `>`: what the `HtmlControl` classes (`HtmlForm`, `HtmlHead`, `HtmlMeta`) do. No line
    /// break and no indent.
    pub fn html_control_begin(&mut self, tag: &str, closing: bool) {
        let a = self.attr_text();
        self.write(&format!("<{tag}{a}{}", if closing { ">" } else { " />" }));
    }

    /// `RenderBeginTag`.
    pub fn render_begin_tag(&mut self, tag: &str) {
        let kind = kind_of(tag);
        let a = self.attr_text();
        self.write(&format!("<{tag}{a}"));
        match kind {
            Kind::NonClosing => self.out.push_str(" />"),
            _ => self.out.push('>'),
        }
        if kind == Kind::Block {
            self.write_line();
            self.indent += 1;
        }
        self.stack.push(tag.to_owned());
    }

    /// `RenderEndTag`.
    pub fn render_end_tag(&mut self) {
        let Some(tag) = self.stack.pop() else { return };
        match kind_of(&tag) {
            Kind::NonClosing => {}
            Kind::Block => {
                self.write_line();
                self.indent = self.indent.saturating_sub(1);
                self.write(&format!("</{tag}>"));
            }
            Kind::Inline => self.write(&format!("</{tag}>")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_block_and_nested_indent() {
        let mut w = Writer::new();
        w.add_attr("id", "a");
        w.render_begin_tag("div");
        w.add_attr("class", "x y");
        w.render_begin_tag("span");
        w.write("t");
        w.render_end_tag();
        w.render_end_tag();
        assert_eq!(w.finish(), "<div id=\"a\">\r\n\t<span class=\"x&#32;y\">t</span>\r\n</div>");
    }

    #[test]
    fn empty_div_has_blank_line() {
        let mut w = Writer::new();
        w.add_attr("id", "a");
        w.render_begin_tag("div");
        w.add_attr("id", "b");
        w.render_begin_tag("div");
        w.render_end_tag();
        w.render_end_tag();
        assert_eq!(w.finish(), "<div id=\"a\">\r\n\t<div id=\"b\">\r\n\r\n\t</div>\r\n</div>");
    }

    #[test]
    fn non_closing_and_inline() {
        let mut w = Writer::new();
        w.add_attr("src", "x");
        w.render_begin_tag("img");
        w.render_end_tag();
        assert_eq!(w.finish(), "<img src=\"x\" />");
    }
}
