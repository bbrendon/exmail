//! HTML to plain text the way Exchange writes the text of a message body (`Preview`, `PidTagPreview`).
//!
//! Port of the paragraph and line logic of `Microsoft.Exchange.Data.TextConverters.Internal.Html.HtmlToTextConverter`
//! (`PushElement` / `PopElement` / `EndParagraph` / `StartParagraphOrLine`): a `p` is surrounded by a blank line, a block
//! element (`div`, headings, `table`, ...) only ends the line, `br` ends the line, list items start on their own line with a
//! bullet, runs of blanks are one blank, anchors and images contribute their text only. Lines end with CR LF.

const NL: &str = "\r\n";

#[derive(Default)]
struct Conv {
    out: String,
    line_started: bool,
    wide_gap: bool,
    after_first_paragraph: bool,
    next_paragraph_close_wide_gap: bool,
    ignore_next_p: bool,
    list_level: u32,
    list_ordered: bool,
    list_index: u32,
    inside_pre: bool,
    inside_comment: bool,
    pending_space: bool,
}

/// The tags `HtmlDtd` declares with `blockElement: true` that `PushElement` / `PopElement` have no case of their own for.
fn is_block(name: &str) -> bool {
    matches!(
        name,
        "address" | "blockquote" | "body" | "caption" | "center" | "fieldset" | "form" | "frame" | "frameset" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "head" | "html"
            | "iframe" | "isindex" | "legend" | "marquee" | "optgroup" | "table" | "tbody" | "tc" | "tfoot" | "thead" | "tr"
    )
}

impl Conv {
    fn end_paragraph(&mut self, wide: bool) {
        if self.line_started {
            self.out.push_str(NL);
            self.line_started = false;
        }
        self.wide_gap |= wide;
        self.pending_space = false;
    }

    fn end_line(&mut self) {
        self.out.push_str(NL);
        self.line_started = false;
        self.wide_gap = false;
        self.pending_space = false;
    }

    fn start_line(&mut self) {
        if self.wide_gap {
            if self.after_first_paragraph {
                self.out.push_str(NL);
            }
            self.wide_gap = false;
        }
        self.line_started = true;
        self.after_first_paragraph = true;
    }

    fn put(&mut self, s: &str) {
        if !self.line_started {
            self.start_line();
        }
        self.out.push_str(s);
    }

    fn text(&mut self, t: &str) {
        for c in t.chars() {
            if self.inside_pre {
                match c {
                    '\r' => {}
                    '\n' => self.end_line(),
                    c => self.put(c.encode_utf8(&mut [0; 4])),
                }
            } else if c == '\u{a0}' {
                self.put(" ");
            } else if c.is_whitespace() {
                // Blanks at the start of a line are dropped, a run of them is one.
                if self.line_started {
                    self.pending_space = true;
                }
            } else {
                if self.pending_space {
                    self.out.push(' ');
                    self.pending_space = false;
                }
                self.put(c.encode_utf8(&mut [0; 4]));
            }
        }
    }

    fn start(&mut self, name: &str) {
        match name {
            "script" | "style" | "title" | "noembed" | "noframes" => self.inside_comment = true,
            "td" | "th" => {
                if self.line_started {
                    self.out.push('\t');
                    self.pending_space = false;
                }
            }
            "p" => {
                if !self.ignore_next_p {
                    self.end_paragraph(true);
                }
                self.next_paragraph_close_wide_gap = true;
            }
            "br" | "option" => self.end_line(),
            "hr" => {
                self.end_paragraph(false);
                self.put("________________________________");
                self.end_paragraph(false);
            }
            "dir" | "menu" | "ol" | "ul" => {
                self.end_paragraph(self.list_level == 0);
                if self.list_level < 10 {
                    self.list_level += 1;
                    if self.list_level == 1 {
                        self.list_index = 1;
                        self.list_ordered = name == "ol";
                    }
                }
                self.next_paragraph_close_wide_gap = false;
            }
            "li" => {
                self.end_paragraph(false);
                self.put("  ");
                for _ in 1..self.list_level {
                    self.put("   ");
                }
                if self.list_level > 1 || !self.list_ordered {
                    self.put("*   ");
                } else {
                    let n = self.list_index.to_string();
                    self.put(&n);
                    self.put(if n.len() == 1 { ".  " } else { ". " });
                    self.list_index += 1;
                }
                self.pending_space = false;
            }
            "dl" => self.end_paragraph(true),
            "dt" | "dd" => {
                if self.line_started {
                    self.end_line();
                }
            }
            "listing" | "plaintext" | "pre" | "xmp" => {
                self.end_paragraph(true);
                self.inside_pre = true;
            }
            "div" => self.end_paragraph(false),
            "font" | "img" | "image" | "span" | "a" => {}
            n if is_block(n) => self.end_paragraph(false),
            _ => {}
        }
        self.ignore_next_p = name == "li";
    }

    fn end(&mut self, name: &str) {
        match name {
            "script" | "style" | "title" | "noembed" | "noframes" => self.inside_comment = false,
            "td" | "th" => self.line_started = true,
            "p" => {
                self.end_paragraph(self.next_paragraph_close_wide_gap);
                self.next_paragraph_close_wide_gap = true;
            }
            "br" | "option" => self.end_line(),
            "hr" => {
                self.end_paragraph(false);
                self.put("________________________________");
                self.end_paragraph(false);
            }
            "dir" | "menu" | "ol" | "ul" => {
                self.list_level = self.list_level.saturating_sub(1);
                self.end_paragraph(self.list_level == 0);
            }
            "listing" | "plaintext" | "pre" | "xmp" => {
                self.end_paragraph(true);
                self.inside_pre = false;
            }
            "div" => self.end_paragraph(false),
            "font" | "span" | "dd" | "dt" | "img" | "image" | "a" | "li" => {}
            n if is_block(n) => self.end_paragraph(false),
            _ => {}
        }
        self.ignore_next_p = false;
    }
}

fn entity(name: &str) -> Option<char> {
    if let Some(n) = name.strip_prefix('#') {
        let v = match n.strip_prefix(['x', 'X']) {
            Some(h) => u32::from_str_radix(h, 16).ok()?,
            None => n.parse().ok()?,
        };
        return char::from_u32(v);
    }
    Some(match name {
        "lt" => '<',
        "gt" => '>',
        "amp" => '&',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "copy" => '\u{a9}',
        "reg" => '\u{ae}',
        "hellip" => '\u{2026}',
        "ndash" => '\u{2013}',
        "mdash" => '\u{2014}',
        "lsquo" => '\u{2018}',
        "rsquo" => '\u{2019}',
        "ldquo" => '\u{201c}',
        "rdquo" => '\u{201d}',
        "bull" => '\u{2022}',
        "euro" => '\u{20ac}',
        _ => return None,
    })
}

/// The text of an HTML body (lines end with CR LF, no trailing line break handling: callers trim).
pub fn html_to_text(html: &str) -> String {
    let mut c = Conv { next_paragraph_close_wide_gap: true, ..Default::default() };
    let b = html.as_bytes();
    let mut i = 0;
    let mut text = String::new();
    let flush = |c: &mut Conv, text: &mut String| {
        if !text.is_empty() {
            if !c.inside_comment {
                c.text(text);
            }
            text.clear();
        }
    };
    while i < b.len() {
        if b[i] == b'<' {
            let rest = &html[i..];
            if rest.starts_with("<!--") {
                flush(&mut c, &mut text);
                i += rest.find("-->").map_or(rest.len(), |e| e + 3);
                continue;
            }
            let next = rest.as_bytes().get(1).copied().unwrap_or(0);
            if next == b'!' || next == b'?' {
                flush(&mut c, &mut text);
                i += rest.find('>').map_or(rest.len(), |e| e + 1);
                continue;
            }
            if next == b'/' || next.is_ascii_alphabetic() {
                flush(&mut c, &mut text);
                // The tag ends at the first `>` outside a quoted attribute value.
                let mut j = i + 1;
                let mut quote = 0u8;
                while j < b.len() {
                    match (b[j], quote) {
                        (b'"' | b'\'', 0) => quote = b[j],
                        (q, qq) if q == qq => quote = 0,
                        (b'>', 0) => break,
                        _ => {}
                    }
                    j += 1;
                }
                let inner = &html[i + 1..j.min(html.len())];
                let closing = inner.starts_with('/');
                let name: String = inner.trim_start_matches('/').chars().take_while(|ch| ch.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
                // While a script or style is open only its end tag counts.
                if closing {
                    c.end(&name);
                } else if !c.inside_comment {
                    c.start(&name);
                    if inner.trim_end().ends_with('/') && !matches!(name.as_str(), "br" | "img" | "hr") {
                        c.end(&name);
                    }
                }
                i = (j + 1).min(html.len());
                continue;
            }
        }
        if b[i] == b'&'
            && let Some(semi) = html.as_bytes()[i..(i + 12).min(b.len())].iter().position(|c| *c == b';')
            && let Some(ch) = entity(&html[i + 1..i + semi])
        {
            text.push(ch);
            i += semi + 1;
            continue;
        }
        let ch = html[i..].chars().next().unwrap_or(' ');
        text.push(ch);
        i += ch.len_utf8();
    }
    flush(&mut c, &mut text);
    if c.line_started {
        c.out.push_str(NL);
    }
    c.out
}

#[cfg(test)]
mod tests {
    use super::html_to_text;

    #[test]
    fn paragraphs_are_separated_by_a_blank_line() {
        // Lab (OWA Preview): "a</p><p>b" and "</p><img><p>" read "a\r\n\r\nb".
        assert_eq!(html_to_text("<p>a</p><p>b</p>"), "a\r\n\r\nb\r\n");
        assert_eq!(html_to_text("<p>Hello <b>t</b>, <a href=\"http://e/x?a>b\">l</a>.</p><img src=\"http://i/p.png\"><p>End</p>"), "Hello t, l.\r\n\r\nEnd\r\n");
    }

    #[test]
    fn blocks_and_breaks() {
        assert_eq!(html_to_text("<div>a</div><div>b</div>"), "a\r\nb\r\n");
        assert_eq!(html_to_text("a<br>b"), "a\r\nb\r\n");
        assert_eq!(html_to_text("<style>p{x}</style><body>  a \n  b &amp; &#67; <script>x</script></body>"), "a b & C\r\n");
        assert_eq!(html_to_text("<ul><li>x</li><li>y</li></ul>z"), "  *   x\r\n  *   y\r\n\r\nz\r\n");
    }
}
