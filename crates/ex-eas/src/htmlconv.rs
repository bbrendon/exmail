//! The body converters ActiveSync gets from Exchange's text converters (Microsoft.Exchange.Data.TextConverters):
//! plain text -> HTML (TextFormatConverter + HtmlFormatOutput) and HTML -> HTML (HtmlToHtmlConverter with
//! FilterHtml and the SafeHtmlCallback of AirSync), both written through the HtmlWriter's line-break rules.
//!
//! Only what simple messages need is ported: the document skeleton, the writer's line breaking (`HtmlDtd` Fmt and
//! Fill codes), whitespace handling, hyperlink recognition in text, tag/attribute filtering and the CSS rewrite of
//! style elements. Checked against lab recordings (tests/live/eas_client.py bodies).

// ------------------------------------------------------------------------------------------------ tag table

#[derive(Clone, Copy, PartialEq)]
enum Fmt {
    Brk,
    Nbr,
    Aut,
}

struct TagDef {
    /// Fill codes (left-begin, right-begin, left-end, right-end): b'P' put, b'E' eat, b'N' null.
    fill: [u8; 4],
    fmt: [Fmt; 4],
}

fn tag_def(name: &str) -> TagDef {
    use Fmt::{Aut, Brk, Nbr};
    let (fill, fmt): (&[u8; 4], [Fmt; 4]) = match name {
        "address" | "blockquote" | "center" | "div" | "dl" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" => {
            (b"PEPE", [Brk, Nbr, Nbr, Brk])
        }
        "body" => (b"PEPE", [Brk; 4]),
        "br" => (b"PEPE", [Nbr, Brk, Nbr, Brk]),
        "dir" | "menu" | "ol" | "ul" => (b"PEPE", [Brk, Brk, Nbr, Brk]),
        "head" | "html" => (b"PNPN", [Brk; 4]),
        "hr" | "iframe" => (b"PNPN", [Brk; 4]),
        "li" => (b"PEPE", [Brk, Nbr, Nbr, Nbr]),
        "meta" => (b"NNNN", [Brk; 4]),
        "pre" | "plaintext" | "xmp" => (b"PPPE", [Brk, Nbr, Nbr, Brk]),
        "table" | "tbody" | "tfoot" | "thead" | "tr" => (b"PEPE", [Brk; 4]),
        "td" | "th" => (b"PEPE", [Brk, Nbr, Nbr, Brk]),
        "tc" | "caption" | "legend" | "colgroup" => (b"PEPE", [Aut; 4]),
        "dd" | "dt" => (b"PEPE", [Aut; 4]),
        "title" => (b"PNPN", [Brk, Nbr, Nbr, Brk]),
        "img" | "input" | "select" | "textarea" | "applet" | "embed" => (b"PPPP", [Aut; 4]),
        "listing" => (b"PPPE", [Aut; 4]),
        "marquee" => (b"PEEE", [Aut; 4]),
        "fieldset" => (b"PEPP", [Aut; 4]),
        "object" => (b"EEEE", [Aut; 4]),
        "button" => (b"EEEP", [Aut; 4]),
        "option" => (b"PEEP", [Aut; 4]),
        "script" => (b"NNNN", [Aut; 4]),
        _ => (b"PNPN", [Aut; 4]),
    };
    TagDef { fill: *fill, fmt }
}

fn is_empty_tag(name: &str) -> bool {
    matches!(name, "br" | "hr" | "img" | "meta" | "input" | "link" | "base" | "col" | "area" | "param" | "embed" | "wbr" | "basefont" | "frame")
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "address" | "blockquote" | "body" | "caption" | "center" | "dd" | "dir" | "div" | "dl" | "dt" | "fieldset" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "head" | "hr"
            | "html" | "iframe" | "legend" | "li" | "listing" | "marquee" | "menu" | "ol" | "p" | "plaintext" | "pre" | "table" | "tbody" | "tc" | "td" | "tfoot" | "th" | "thead" | "tr"
            | "ul"
    )
}

fn is_literal_ws(name: &str) -> bool {
    matches!(name, "pre" | "listing" | "plaintext" | "xmp" | "textarea")
}

// ------------------------------------------------------------------------------------------------ writer

struct Writer {
    out: String,
    line: usize,
    text_line: usize,
    last_ws: bool,
    allow_ws: bool,
    literal_ws: usize,
    /// HtmlWriter.autoNewLines: line breaks from the tag table (HTML -> HTML); the format converters break explicitly.
    auto: bool,
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

impl Writer {
    fn new(auto: bool) -> Writer {
        Writer { out: String::new(), line: 0, text_line: 0, last_ws: false, allow_ws: false, literal_ws: 0, auto }
    }

    /// Characters the output charset needs a fallback for (IFallback.FallBackChar): markup characters and no-break space.
    fn push_escaped(&mut self, s: &str) {
        for ch in s.chars() {
            match ch {
                '<' => self.out.push_str("&lt;"),
                '>' => self.out.push_str("&gt;"),
                '&' => self.out.push_str("&amp;"),
                '"' => self.out.push_str("&quot;"),
                '\u{a0}' => self.out.push_str("&nbsp;"),
                c => self.out.push(c),
            }
        }
    }

    fn raw(&mut self, s: &str) {
        self.out.push_str(s);
        self.line += utf16_len(s);
    }

    /// `far_east`: the next character is a far-east one (HtmlWriter.WriteText() passes U+3000 for text that arrives
    /// through the sink), which keeps the space at the start of the new line.
    fn output_last_whitespace(&mut self, far_east: bool) {
        if self.line > 255 && self.auto {
            self.out.push_str("\r\n");
            self.line = 0;
            if far_east {
                self.out.push(' ');
                self.line += 1;
            }
        } else {
            self.out.push(' ');
            self.line += 1;
        }
        self.text_line += 1;
        self.last_ws = false;
    }

    /// HtmlWriter.WriteTagBegin ... WriteTagEnd for a tag whose attributes are known.
    fn tag(&mut self, name: &str, attrs: &[(String, String)], is_end: bool) {
        let def = tag_def(name);
        let left = if is_end { 2 } else { 0 };
        let right = left + 1;
        if self.auto && self.literal_ws == 0 {
            let flag = self.last_ws;
            if self.line != 0 {
                let long = self.line > 80 && (self.last_ws || self.allow_ws || def.fill[left] == b'E');
                if def.fmt[left] == Fmt::Brk || long {
                    self.out.push_str("\r\n");
                    self.line = 0;
                    self.last_ws = false;
                }
            }
            self.allow_ws = (def.fill[right] == b'E' || (flag && def.fill[right] == b'N')) && !(name == "body" && is_end);
        }
        if self.last_ws {
            self.out.push(' ');
            self.line += 1;
            self.last_ws = false;
        }
        if is_block(name) || name == "br" {
            self.text_line = 0;
        }
        if is_end && is_literal_ws(name) {
            self.literal_ws = self.literal_ws.saturating_sub(1);
        }
        self.out.push('<');
        self.line += 1;
        if is_end {
            self.out.push('/');
            self.line += 1;
        }
        self.raw(name);
        if !is_end {
            for (k, v) in attrs {
                self.out.push(' ');
                self.out.push_str(k);
                self.line += 1 + utf16_len(k);
                if !v.is_empty() || !matches!(k.as_str(), "nowrap" | "noshade" | "compact" | "checked" | "selected" | "disabled" | "readonly" | "multiple") {
                    self.out.push_str("=\"");
                    self.push_escaped(v);
                    self.out.push('"');
                    self.line += 3 + utf16_len(v);
                }
            }
        }
        self.out.push('>');
        self.line += 1;
        if is_end && matches!(name, "li" | "dd" | "dt") {
            self.line = 0;
        }
        if self.auto && self.literal_ws == 0 {
            let long = self.line > 80 && (self.allow_ws || def.fill[right] == b'E');
            if def.fmt[right] == Fmt::Brk || long {
                self.out.push_str("\r\n");
                self.line = 0;
            }
        }
        if !is_end && !is_empty_tag(name) && is_literal_ws(name) {
            self.literal_ws += 1;
        }
    }

    fn new_line(&mut self, optional: bool) {
        if !optional || (self.line != 0 && self.literal_ws == 0) {
            self.out.push_str("\r\n");
            self.line = 0;
            self.last_ws = false;
            self.allow_ws = false;
        }
    }

    fn text(&mut self, s: &str) {
        self.text_from(s, false);
    }

    fn text_from(&mut self, s: &str, far_east: bool) {
        if s.is_empty() {
            return;
        }
        if self.last_ws {
            self.output_last_whitespace(far_east);
        }
        self.push_escaped(s);
        let n = utf16_len(s);
        self.line += n;
        self.text_line += n;
        self.allow_ws = false;
    }

    fn nbsp(&mut self, count: usize) {
        if self.last_ws {
            self.output_last_whitespace(false);
        }
        self.line += count;
        self.text_line += count;
        for _ in 0..count {
            self.out.push_str("&nbsp;");
        }
        self.allow_ws = false;
    }

    fn space(&mut self, count: usize) {
        if self.literal_ws == 0 {
            if self.line == 0 && count == 1 {
                self.out.push_str("&nbsp;");
                return;
            }
            let mut count = count;
            if self.last_ws {
                self.line += 1;
                self.out.push_str("&nbsp;");
            }
            self.line += count.saturating_sub(1);
            self.text_line += count.saturating_sub(1);
            while count > 1 {
                self.out.push_str("&nbsp;");
                count -= 1;
            }
            self.last_ws = true;
            self.allow_ws = false;
        } else {
            for _ in 0..count {
                self.out.push(' ');
            }
            self.line += count;
            self.text_line += count;
            self.last_ws = false;
            self.allow_ws = false;
        }
    }

    fn tabulation(&mut self, count: usize) {
        let n = self.text_line / 8 * 8 + 8 * count - self.text_line;
        self.space(n);
    }

    fn collapsed_whitespace(&mut self) {
        self.last_ws = true;
        self.allow_ws = false;
    }

    fn end_text_chunk(&mut self) {
        if self.last_ws {
            self.output_last_whitespace(false);
        }
    }

    fn start_text_chunk(&mut self) {
        self.last_ws = false;
    }
}

fn meta_tag(w: &mut Writer) {
    let attrs = [("http-equiv".to_owned(), "Content-Type".to_owned()), ("content".to_owned(), "text/html; charset=utf-8".to_owned())];
    w.tag("meta", &attrs, false);
}

// ------------------------------------------------------------------------------------------------ text -> HTML

fn start_delim(c: char) -> bool {
    matches!(c, '<' | '"' | '\'' | '(' | '[')
}

fn end_delim(c: char) -> bool {
    matches!(c, '>' | '"' | '\'' | ')' | ']')
}

/// HtmlFormatOutput.RecognizeHyperLink: (offset, length, prefix) of a link inside a word.
fn recognize_hyperlink(w: &[char]) -> Option<(usize, usize, &'static str)> {
    let n = w.len().min(30);
    let at = |i: usize| w.get(i).copied().unwrap_or('\0');
    let mut offset = 0usize;
    let mut found = false;
    while (offset as isize) < (n as isize - 10).min(20) {
        if start_delim(w[offset]) {
            found = true;
            break;
        }
        offset += 1;
    }
    if !found {
        offset = 0;
    }
    let mut had_start = false;
    while offset + 4 < n && start_delim(w[offset]) {
        had_start = true;
        offset += 1;
    }
    let starts = |s: &str| s.chars().enumerate().all(|(k, c)| at(offset + k) == c);
    let rest = n.saturating_sub(offset);
    let mut prefix = "";
    let ok = if at(offset) == '\\' {
        if at(offset + 1) == '\\' && at(offset + 2).is_alphanumeric() {
            prefix = "file://";
            true
        } else {
            false
        }
    } else if at(offset) == 'h' {
        rest > 4 && starts("http") && (at(offset + 4) == ':' || (rest > 5 && at(offset + 4) == 's' && at(offset + 5) == ':'))
    } else if at(offset) == 'f' {
        (rest > 3 && starts("ftp:")) || (rest > 6 && starts("file://"))
    } else if at(offset) == 'm' {
        rest > 6 && starts("mailto:")
    } else if at(offset) == 'w' {
        if rest > 3 && starts("www.") {
            prefix = "http://";
            true
        } else {
            false
        }
    } else {
        rest > 7 && starts("notes://")
    };
    if !ok {
        return None;
    }
    let mut num = w.len();
    if had_start {
        while num > offset && !end_delim(w[num - 1]) {
            num -= 1;
        }
        while num > offset && end_delim(w[num - 1]) {
            num -= 1;
        }
    } else {
        while num > 0 && (end_delim(w[num - 1]) || matches!(w[num - 1], '.' | ',' | ';')) {
            num -= 1;
        }
    }
    Some((offset, num.saturating_sub(offset), prefix))
}

fn link_tag(w: &mut Writer, href: &str, text: &str) {
    let mut attrs = vec![("href".to_owned(), href.to_owned())];
    if href.starts_with("http://") || href.starts_with("https://") {
        attrs.push(("target".to_owned(), "_BLANK".to_owned()));
    }
    w.tag("a", &attrs, false);
    w.text(text);
    w.tag("a", &[], true);
}

fn text_word(w: &mut Writer, word: &[char]) {
    let s = |c: &[char]| c.iter().collect::<String>();
    if word.len() > 10
        && word.len() < 4096
        && let Some((off, len, prefix)) = recognize_hyperlink(word)
    {
        if off > 0 {
            w.text(&s(&word[..off]));
        }
        let url = s(&word[off..off + len]);
        link_tag(w, &format!("{prefix}{url}"), &url);
        if off + len < word.len() {
            w.text(&s(&word[off + len..]));
        }
        return;
    }
    w.text(&s(word));
}

/// Plain text as HTML (the body of a text message asked for as type 2).
pub fn text_to_html(text: &str) -> String {
    let mut w = Writer::new(false);
    w.tag("html", &[], false);
    w.tag("head", &[], false);
    meta_tag(&mut w);
    w.new_line(true);
    w.tag("meta", &[("name".to_owned(), "Generator".to_owned()), ("content".to_owned(), "Microsoft Exchange Server".to_owned())], false);
    w.new_line(true);
    w.raw("<!-- converted from text -->");
    w.new_line(true);
    w.raw("<style><!-- .EmailQuote { margin-left: 1pt; padding-left: 4pt; border-left: #800000 2px solid; } --></style>");
    w.tag("head", &[], true);
    w.new_line(true);
    w.tag("body", &[], false);
    w.new_line(true);
    w.tag("font", &[("size".to_owned(), "2".to_owned())], false);
    w.tag("span", &[("style".to_owned(), "font-size:10pt;".to_owned())], false);
    w.tag("div", &[("class".to_owned(), "PlainText".to_owned())], false);
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    w.start_text_chunk();
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\r' | '\n' => {
                i += if c == '\r' && chars.get(i + 1) == Some(&'\n') { 2 } else { 1 };
                w.end_text_chunk();
                w.tag("br", &[], false);
                w.new_line(true);
                w.start_text_chunk();
            }
            ' ' => {
                let n = chars[i..].iter().take_while(|c| **c == ' ').count();
                w.space(n);
                i += n;
            }
            '\t' => {
                let n = chars[i..].iter().take_while(|c| **c == '\t').count();
                w.tabulation(n);
                i += n;
            }
            '\u{a0}' => {
                let n = chars[i..].iter().take_while(|c| **c == '\u{a0}').count();
                w.nbsp(n);
                i += n;
            }
            _ => {
                let n = chars[i..].iter().take_while(|c| !matches!(c, ' ' | '\t' | '\r' | '\n' | '\u{a0}')).count();
                text_word(&mut w, &chars[i..i + n]);
                i += n;
            }
        }
    }
    w.end_text_chunk();
    w.tag("div", &[], true);
    w.tag("span", &[], true);
    w.tag("font", &[], true);
    w.new_line(true);
    w.tag("body", &[], true);
    w.new_line(true);
    w.tag("html", &[], true);
    w.new_line(true);
    w.out
}

// ------------------------------------------------------------------------------------------------ HTML -> HTML

#[derive(Debug, Clone)]
enum Tok {
    Start { name: String, attrs: Vec<(String, String)> },
    End(String),
    Text(String),
    Skip,
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        let end = rest[1..].find([';', ' ', '&', '<']).filter(|e| rest.as_bytes()[1 + e] == b';');
        let decoded = end.and_then(|e| {
            let name = &rest[1..1 + e];
            let ch = if let Some(num) = name.strip_prefix('#') {
                let v = match num.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok(),
                    None => num.parse().ok(),
                };
                v.and_then(char::from_u32)
            } else {
                match name {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some('\u{a0}'),
                    "copy" => Some('\u{a9}'),
                    "reg" => Some('\u{ae}'),
                    "auml" => Some('\u{e4}'),
                    "ouml" => Some('\u{f6}'),
                    "uuml" => Some('\u{fc}'),
                    "szlig" => Some('\u{df}'),
                    "eacute" => Some('\u{e9}'),
                    "ndash" => Some('\u{2013}'),
                    "mdash" => Some('\u{2014}'),
                    "hellip" => Some('\u{2026}'),
                    "euro" => Some('\u{20ac}'),
                    _ => None,
                }
            };
            ch.map(|c| (c, e + 2))
        });
        match decoded {
            Some((c, n)) => {
                out.push(c);
                rest = &rest[n..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn tokenize(html: &str) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("<!--") {
            let end = r.find("-->").map_or(r.len(), |e| e + 3);
            rest = &r[end..];
            toks.push(Tok::Skip);
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            let end = rest.find('>').map_or(rest.len(), |e| e + 1);
            rest = &rest[end..];
            toks.push(Tok::Skip);
        } else if rest.starts_with('<') && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/') {
            let Some(end) = find_tag_end(rest) else {
                toks.push(Tok::Text(rest.to_owned()));
                break;
            };
            let inner = &rest[1..end];
            rest = &rest[end + 1..];
            if let Some(n) = inner.strip_prefix('/') {
                let name = n.trim().to_ascii_lowercase();
                toks.push(Tok::End(name));
                continue;
            }
            let inner = inner.trim_end_matches('/');
            let name_end = inner.find(|c: char| c.is_whitespace()).unwrap_or(inner.len());
            let name = inner[..name_end].to_ascii_lowercase();
            let attrs = parse_attrs(&inner[name_end..]);
            let raw_text = matches!(name.as_str(), "script" | "style" | "title" | "textarea");
            toks.push(Tok::Start { name: name.clone(), attrs });
            if raw_text {
                let close = format!("</{name}");
                let lower = rest.to_ascii_lowercase();
                let end = lower.find(&close).unwrap_or(rest.len());
                if end > 0 {
                    toks.push(Tok::Text(rest[..end].to_owned()));
                }
                rest = &rest[end..];
            }
        } else {
            // Text runs up to the next tag; the first character may be several bytes long (U+FEFF, ...).
            let first = rest.chars().next().map_or(1, char::len_utf8);
            let end = rest[first..].find('<').map_or(rest.len(), |e| e + first);
            toks.push(Tok::Text(rest[..end].to_owned()));
            rest = &rest[end..];
        }
    }
    toks
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(i),
            _ => {}
        }
    }
    None
}

fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_whitespace() || b[i] == '/') {
            i += 1;
        }
        let start = i;
        while i < b.len() && !b[i].is_whitespace() && b[i] != '=' && b[i] != '/' {
            i += 1;
        }
        if start == i {
            break;
        }
        let name: String = b[start..i].iter().collect::<String>().to_ascii_lowercase();
        while i < b.len() && b[i].is_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < b.len() && b[i] == '=' {
            i += 1;
            while i < b.len() && b[i].is_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == '"' || b[i] == '\'') {
                let q = b[i];
                i += 1;
                let vs = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                val = b[vs..i].iter().collect();
                i += 1;
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_whitespace() {
                    i += 1;
                }
                val = b[vs..i].iter().collect();
            }
        }
        out.push((name, decode_entities(&val)));
    }
    out
}

/// Tags that go away together with their content.
fn drops_content(name: &str) -> bool {
    matches!(name, "script" | "title" | "iframe" | "object" | "embed" | "applet" | "noembed" | "noframes" | "xml" | "textarea")
}

/// Tags that go away, the content stays.
fn drops_tag(name: &str) -> bool {
    matches!(name, "meta" | "link" | "base" | "html_" | "basefont") || name.contains(':')
}

fn is_head_tag(name: &str) -> bool {
    matches!(name, "title" | "meta" | "style" | "script" | "link" | "base")
}

fn closes_p(name: &str) -> bool {
    matches!(
        name,
        "p" | "div" | "ul" | "ol" | "dl" | "table" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre" | "blockquote" | "hr" | "form" | "address" | "center" | "li" | "dd" | "dt"
    )
}

fn keep_css_property(name: &str) -> bool {
    !(name.starts_with("mso-") || name == "panose-1" || name.starts_with("-")) && !name.is_empty()
}

fn css_props(body: &str) -> Vec<String> {
    body.split(';')
        .filter_map(|p| {
            let (n, v) = p.split_once(':')?;
            let (n, v) = (n.trim().to_ascii_lowercase(), v.trim());
            let lv = v.to_ascii_lowercase();
            (keep_css_property(&n) && !v.is_empty() && !lv.contains("expression(") && !lv.contains("javascript:")).then(|| format!("{n}:{v}"))
        })
        .collect()
}

fn strip_css_comments(css: &str) -> String {
    let mut out = String::new();
    let mut rest = css;
    while let Some(p) = rest.find("/*") {
        out.push_str(&rest[..p]);
        rest = rest[p + 2..].find("*/").map_or("", |e| &rest[p + 2 + e + 2..]);
    }
    out.push_str(rest);
    out.replace("<!--", "").replace("-->", "")
}

/// FlushCssInStyleTag: the rules of a style element, one selector list and property block each.
fn flush_style(w: &mut Writer, css: &str) {
    let css = strip_css_comments(css);
    w.new_line(false);
    w.raw("<!--");
    w.new_line(false);
    let mut rest = css.as_str();
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else { break };
        let selectors: Vec<String> =
            rest[..open].split(',').map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty()).collect();
        let props = css_props(&rest[open + 1..open + close]);
        rest = &rest[open + close + 1..];
        if selectors.is_empty() || props.is_empty() {
            continue;
        }
        w.out.push_str(&selectors.join(", "));
        w.out.push_str("\r\n\t{");
        w.out.push_str(&props.join(";\r\n\t"));
        w.out.push_str("}\r\n");
        w.line = 0;
    }
    w.raw("-->");
    w.new_line(false);
}

fn filter_attrs(name: &str, attrs: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut style = None;
    let mut redirect = false;
    let (mut height, mut width) = (None, None);
    for (k, v) in attrs {
        if k == "height" || k == "width" {
            *(if k == "height" { &mut height } else { &mut width }) = Some(v.clone());
            continue;
        }
        if k.starts_with("on") || k == "target" && name == "a" {
            continue;
        }
        if k == "style" {
            let props = css_props(v);
            if !props.is_empty() {
                style = Some(props.join("; "));
            }
            continue;
        }
        if matches!(k.as_str(), "href" | "src" | "background") {
            let lv = v.trim().to_ascii_lowercase();
            if lv.starts_with("javascript:") || lv.starts_with("vbscript:") {
                continue;
            }
            if k == "href" && (lv.starts_with("http://") || lv.starts_with("https://") || lv.starts_with("mhtml:")) && name == "a" {
                redirect = true;
            }
        }
        out.push((k.clone(), v.clone()));
    }
    if let Some(s) = style {
        out.push(("style".to_owned(), s));
    }
    if let Some(v) = height {
        out.push(("height".to_owned(), v));
    }
    if let Some(v) = width {
        out.push(("width".to_owned(), v));
    }
    if redirect {
        out.push(("target".to_owned(), "_BLANK".to_owned()));
    }
    out
}

struct Conv {
    w: Writer,
    inside_html: bool,
    inside_head: bool,
    meta_injected: bool,
    /// Whitespace after this tag is dropped (the tag's fill code on that side is EAT).
    eat_next_ws: bool,
}

impl Conv {
    fn inject_meta(&mut self, tag: Option<&str>, is_end: bool) {
        if self.meta_injected {
            return;
        }
        match tag {
            Some("html") if !self.inside_html && !is_end => self.inside_html = true,
            Some("head") if !self.inside_head && !is_end => self.inside_head = true,
            _ => {
                if self.inside_html && !self.inside_head {
                    self.w.new_line(true);
                    self.w.tag("head", &[], false);
                    self.w.new_line(true);
                    meta_tag(&mut self.w);
                    self.w.tag("head", &[], true);
                    self.w.new_line(true);
                } else {
                    if self.inside_head {
                        self.w.new_line(true);
                    }
                    meta_tag(&mut self.w);
                }
                self.meta_injected = true;
            }
        }
    }

    fn start(&mut self, name: &str, attrs: &[(String, String)]) {
        self.inject_meta(Some(name), false);
        let attrs = filter_attrs(name, attrs);
        self.w.tag(name, &attrs, false);
        self.eat_next_ws = tag_def(name).fill[1] == b'E';
    }

    fn end(&mut self, name: &str) {
        self.inject_meta(Some(name), true);
        self.w.tag(name, &[], true);
        self.eat_next_ws = tag_def(name).fill[3] == b'E';
    }

    fn text(&mut self, raw: &str) {
        let s = decode_entities(raw);
        let mut first = true;
        let mut rest = s.as_str();
        while !rest.is_empty() {
            let ws = rest.starts_with(|c: char| c.is_whitespace() && c != '\u{a0}');
            let n = rest.find(|c: char| (c.is_whitespace() && c != '\u{a0}') != ws).unwrap_or(rest.len());
            let (run, tail) = rest.split_at(n);
            rest = tail;
            if ws {
                if self.w.literal_ws > 0 {
                    self.inject_meta(None, false);
                    self.w.out.push_str(&run.replace("\r\n", "\n").replace('\n', "\r\n"));
                    self.w.line += run.len();
                } else if !(first && self.eat_next_ws) && self.meta_injected {
                    self.w.collapsed_whitespace();
                }
            } else {
                self.inject_meta(None, false);
                self.w.text_from(run, true);
            }
            first = false;
        }
        if !s.is_empty() {
            self.eat_next_ws = self.eat_next_ws && s.chars().all(char::is_whitespace);
        }
    }
}

/// Stored HTML as AirSync serves it: normalised, filtered, re-serialised by the HTML writer.
pub fn html_to_html(html: &str) -> String {
    let toks = tokenize(html);
    let mut c = Conv { w: Writer::new(true), inside_html: false, inside_head: false, meta_injected: false, eat_next_ws: true };
    let mut stack: Vec<String> = Vec::new();
    let mut drop_until: Option<String> = None;
    let mut in_style = false;
    let mut style = String::new();
    let mut body_open = false;
    let mut head_open = false;
    // Open html first (the normalising parser always supplies it).
    c.start("html", &[]);
    for tok in toks {
        if let Some(d) = &drop_until {
            if matches!(&tok, Tok::End(n) if n == d) {
                drop_until = None;
            }
            continue;
        }
        if in_style {
            match tok {
                Tok::Text(t) => {
                    style.push_str(&t);
                    continue;
                }
                Tok::End(ref n) if n == "style" => {
                    in_style = false;
                    c.inject_meta(Some("style"), false);
                    c.w.tag("style", &[], false);
                    flush_style(&mut c.w, &style);
                    c.w.tag("style", &[], true);
                    style.clear();
                    continue;
                }
                _ => continue,
            }
        }
        match tok {
            Tok::Skip => {}
            Tok::Start { name, attrs } => {
                if name == "html" {
                    continue;
                }
                if drops_content(&name) {
                    drop_until = Some(name);
                    continue;
                }
                if name == "style" {
                    in_style = true;
                    if !head_open && !body_open {
                        head_open = true;
                    }
                    continue;
                }
                if drops_tag(&name) {
                    continue;
                }
                if name == "head" {
                    head_open = true;
                    c.start("head", &[]);
                    continue;
                }
                if name == "body" {
                    if head_open {
                        c.end("head");
                        head_open = false;
                    }
                    if !body_open {
                        c.start("body", &attrs);
                        body_open = true;
                    }
                    continue;
                }
                if !is_head_tag(&name) && !body_open {
                    if head_open {
                        c.end("head");
                        head_open = false;
                    }
                    c.start("body", &[]);
                    body_open = true;
                }
                if closes_p(&name) {
                    close_to(&mut c, &mut stack, "p", true);
                }
                match name.as_str() {
                    "li" => close_to(&mut c, &mut stack, "li", true),
                    "td" | "th" => {
                        close_to(&mut c, &mut stack, "td", true);
                        close_to(&mut c, &mut stack, "th", true);
                    }
                    "tr" => {
                        close_to(&mut c, &mut stack, "td", true);
                        close_to(&mut c, &mut stack, "th", true);
                        close_to(&mut c, &mut stack, "tr", true);
                        if stack.last().is_some_and(|t| t == "table") {
                            c.start("tbody", &[]);
                            stack.push("tbody".into());
                        }
                    }
                    _ => {}
                }
                c.start(&name, &attrs);
                if !is_empty_tag(&name) {
                    stack.push(name);
                }
            }
            Tok::End(name) => {
                if matches!(name.as_str(), "html" | "body" | "head") {
                    continue;
                }
                if is_empty_tag(&name) && name != "br" {
                    continue;
                }
                if name == "br" {
                    c.start("br", &[]);
                    continue;
                }
                if stack.contains(&name) {
                    close_to(&mut c, &mut stack, &name, false);
                }
            }
            Tok::Text(t) => {
                if t.trim().is_empty() && !body_open {
                    continue;
                }
                if !body_open && !head_open {
                    c.inject_meta(None, false);
                    c.start("body", &[]);
                    body_open = true;
                } else if !body_open && head_open {
                    c.end("head");
                    head_open = false;
                    c.start("body", &[]);
                    body_open = true;
                }
                c.text(&t);
            }
        }
    }
    while let Some(n) = stack.pop() {
        c.end(&n);
    }
    if head_open {
        c.end("head");
    }
    if !body_open {
        c.inject_meta(Some("body"), false);
        c.start("body", &[]);
    }
    c.end("body");
    c.w.new_line(true);
    c.end("html");
    c.w.new_line(true);
    c.w.out
}

/// Closes open elements down to (and including) `name`; with `only_if_top_chain` only when `name` is open.
fn close_to(c: &mut Conv, stack: &mut Vec<String>, name: &str, implied: bool) {
    let Some(pos) = stack.iter().rposition(|t| t == name) else { return };
    if implied {
        // An implied end only crosses inline elements.
        if stack[pos + 1..].iter().any(|t| matches!(t.as_str(), "table" | "div" | "blockquote" | "ul" | "ol" | "td" | "th" | "li")) {
            return;
        }
    }
    while stack.len() > pos {
        if let Some(n) = stack.pop() {
            c.end(&n);
        }
    }
}

// ------------------------------------------------------------------------------------------------ HTML -> text

struct TextOut {
    out: String,
    line_len: usize,
    tail_space: usize,
    any_newlines: bool,
    anchor: Option<String>,
}

impl TextOut {
    fn new_line(&mut self) {
        self.out.push_str("\r\n");
        self.any_newlines = true;
        self.line_len = 0;
        self.tail_space = 0;
    }

    fn space(&mut self, n: usize) {
        self.tail_space += n;
    }

    fn tab(&mut self, count: usize) {
        let pos = self.line_len + self.tail_space;
        self.space(pos / 8 * 8 + 8 * count - pos);
    }

    fn nonspace(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if self.tail_space != 0 {
            self.line_len += self.tail_space;
            self.out.push_str(&" ".repeat(self.tail_space));
            self.tail_space = 0;
        }
        self.out.push_str(s);
        self.line_len += s.chars().count();
    }

    fn close_anchor(&mut self) {
        if let Some(url) = self.anchor.take() {
            let flag = self.tail_space != 0;
            self.nonspace("<");
            self.nonspace(&url.replace(' ', "%20"));
            self.nonspace(">");
            if flag {
                self.space(1);
            }
        }
    }

    fn image(&mut self, url: &str, alt: &str, width: usize, height: usize) {
        if (width != 0 && width < 8) || (height != 0 && height < 8) {
            return;
        }
        let flag = self.tail_space != 0;
        self.nonspace("[");
        if !alt.is_empty() {
            let mut first = true;
            for part in alt.split(|c: char| c.is_whitespace()) {
                if !first {
                    self.space(1);
                }
                first = false;
                self.nonspace(part);
            }
        } else if !url.is_empty() {
            let u = if url.contains('/') && !url.to_ascii_lowercase().starts_with("http://") && !url.to_ascii_lowercase().starts_with("https://") {
                "X".to_owned()
            } else {
                url.replace(' ', "%20")
            };
            self.nonspace(&u);
        } else {
            self.nonspace("X");
        }
        self.nonspace("]");
        if flag {
            self.space(1);
        }
    }
}

struct TextConv {
    o: TextOut,
    has_space: bool,
    eat_space: bool,
    one_nl: bool,
    last_ch: Option<char>,
    line_started: bool,
    wide_gap: bool,
    next_par_wide: bool,
    after_first: bool,
    ignore_next_p: bool,
    inside_pre: bool,
    inside_anchor: bool,
    anchor_url: String,
    anchor_text: String,
    list_level: usize,
    list_index: usize,
    list_ordered: bool,
}

impl TextConv {
    fn start_par_or_line(&mut self) {
        if self.wide_gap {
            if self.after_first {
                self.o.new_line();
            }
            self.wide_gap = false;
        }
        self.line_started = true;
        self.after_first = true;
    }

    fn end_line(&mut self) {
        self.o.new_line();
        self.line_started = false;
        self.wide_gap = false;
    }

    fn end_anchor(&mut self) {
        if self.anchor_text.trim() != self.anchor_url {
            if !self.line_started {
                self.start_par_or_line();
            }
            self.o.close_anchor();
        } else {
            self.o.anchor = None;
        }
        self.inside_anchor = false;
        self.anchor_text.clear();
    }

    fn end_paragraph(&mut self, wide: bool) {
        if self.inside_anchor {
            self.end_anchor();
        }
        if self.line_started {
            self.o.new_line();
            self.line_started = false;
        }
        self.wide_gap |= wide;
    }

    fn output_text(&mut self, s: &str) {
        if !self.line_started {
            self.start_par_or_line();
        }
        self.o.nonspace(s);
    }

    fn lfill(&mut self, code: u8) {
        self.last_ch = None;
        if !self.has_space {
            return;
        }
        if code == b'P' {
            if !self.line_started {
                self.start_par_or_line();
            }
            self.o.space(1);
            self.eat_space = true;
        }
        self.has_space = code == b'N';
    }

    fn rfill(&mut self, code: u8) {
        match code {
            b'E' => {
                self.has_space = false;
                self.eat_space = true;
            }
            b'P' => self.eat_space = false,
            _ => {}
        }
    }

    fn push(&mut self, name: &str) {
        match name {
            "a" => {
                if self.inside_anchor {
                    self.end_anchor();
                }
            }
            "td" | "th" => {
                if self.line_started {
                    self.o.tab(1);
                }
            }
            "p" => {
                if !self.ignore_next_p {
                    self.end_paragraph(true);
                }
                self.next_par_wide = true;
            }
            "br" | "option" => self.end_line(),
            "hr" => {
                self.end_paragraph(false);
                self.output_text("________________________________");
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
                self.next_par_wide = false;
            }
            "li" => {
                self.end_paragraph(false);
                self.output_text("  ");
                for _ in 1..self.list_level {
                    self.output_text("   ");
                }
                if self.list_level > 1 || !self.list_ordered {
                    self.output_text("*");
                    self.o.space(3);
                } else {
                    let n = self.list_index.to_string();
                    self.output_text(&n);
                    self.output_text(".");
                    self.o.space(if n.len() != 1 { 1 } else { 2 });
                    self.list_index += 1;
                }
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
            "font" | "image" | "img" | "span" => {}
            _ => {
                if is_block(name) {
                    self.end_paragraph(false);
                }
            }
        }
        self.ignore_next_p = false;
        if name == "li" {
            self.ignore_next_p = true;
        }
    }

    fn start_attrs(&mut self, name: &str, attrs: &[(String, String)]) {
        let get = |k: &str| attrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        match name {
            "a" => {
                let url = get("href").unwrap_or("").trim();
                if !url.is_empty() && !url.starts_with(['#', '?', ';']) {
                    if !self.line_started {
                        self.start_par_or_line();
                    }
                    let url = url.replace(' ', "%20");
                    self.o.anchor = Some(url.clone());
                    self.inside_anchor = true;
                    self.anchor_url = url;
                    self.anchor_text.clear();
                }
            }
            "img" | "image" => {
                let px = |k: &str| get(k).and_then(|v| v.trim().trim_end_matches("px").parse::<usize>().ok()).map(|v| v.max(1)).unwrap_or(0);
                if !self.line_started {
                    self.start_par_or_line();
                }
                self.o.image(get("src").unwrap_or(""), get("alt").unwrap_or(""), px("width"), px("height"));
            }
            "p" if get("class").is_some_and(|c| c.eq_ignore_ascii_case("msonormal")) => {
                self.wide_gap = false;
                self.next_par_wide = false;
            }
            _ => {}
        }
    }

    fn pop(&mut self, name: &str) {
        match name {
            "a" => {
                if self.inside_anchor {
                    self.end_anchor();
                }
            }
            "td" | "th" => self.line_started = true,
            "p" => {
                self.end_paragraph(self.next_par_wide);
                self.next_par_wide = true;
            }
            "br" | "option" => self.end_line(),
            "hr" => {
                self.end_paragraph(false);
                self.output_text("________________________________");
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
            "font" | "span" | "dd" | "dt" | "image" | "img" => {}
            _ => {
                if is_block(name) {
                    self.end_paragraph(false);
                }
            }
        }
        self.ignore_next_p = false;
    }

    fn text(&mut self, t: &str) {
        if self.inside_anchor {
            self.anchor_text.push_str(t);
        }
        if self.inside_pre {
            if !self.line_started {
                self.start_par_or_line();
            }
            let mut rest = t.replace("\r\n", "\n").replace('\r', "\n");
            while !rest.is_empty() {
                let c = rest.chars().next().unwrap_or(' ');
                let n = if matches!(c, '\n' | '\t' | ' ' | '\u{a0}') { rest.chars().take_while(|x| *x == c).count() } else { rest.chars().take_while(|x| !matches!(x, '\n' | '\t' | ' ' | '\u{a0}')).count() };
                let (run, tail) = rest.split_at(rest.char_indices().nth(n).map_or(rest.len(), |(i, _)| i));
                match c {
                    '\n' => (0..n).for_each(|_| self.o.new_line()),
                    '\t' => self.o.tab(n),
                    ' ' | '\u{a0}' => self.o.tail_space += n,
                    _ => self.o.nonspace(run),
                }
                rest = tail.to_owned();
            }
            return;
        }
        let mut rest = t;
        while !rest.is_empty() {
            let c = rest.chars().next().unwrap_or(' ');
            if c.is_whitespace() && c != '\u{a0}' {
                let end = rest.find(|x: char| !(x.is_whitespace() && x != '\u{a0}')).unwrap_or(rest.len());
                let ws = &rest[..end];
                let nl = ws.chars().map(|x| if x == '\n' { 1 } else { 2 }).sum::<usize>();
                if !self.eat_space && self.after_first {
                    self.has_space = true;
                }
                if self.last_ch.is_some() {
                    if nl == 1 && !self.one_nl {
                        self.one_nl = true;
                    } else {
                        self.last_ch = None;
                    }
                }
                rest = &rest[end..];
            } else if c == '\u{a0}' {
                let n = rest.chars().take_while(|x| *x == '\u{a0}').count();
                if !self.line_started {
                    self.start_par_or_line();
                }
                if self.has_space {
                    self.has_space = false;
                    self.o.space(1);
                }
                self.o.tail_space += n;
                self.eat_space = false;
                self.last_ch = Some('\u{a0}');
                self.one_nl = false;
                rest = &rest[n * '\u{a0}'.len_utf8()..];
            } else {
                let end = rest.find(|x: char| x.is_whitespace()).unwrap_or(rest.len());
                if !self.line_started {
                    self.start_par_or_line();
                }
                if self.has_space {
                    self.has_space = false;
                    self.o.space(1);
                }
                self.o.nonspace(&rest[..end]);
                self.eat_space = false;
                self.last_ch = rest[..end].chars().last();
                self.one_nl = false;
                rest = &rest[end..];
            }
        }
    }
}

/// Stored HTML as plain text (a body of an HTML message asked for as type 1).
pub fn html_to_text(html: &str) -> String {
    let mut c = TextConv {
        o: TextOut { out: String::new(), line_len: 0, tail_space: 0, any_newlines: false, anchor: None },
        has_space: false,
        eat_space: false,
        one_nl: false,
        last_ch: None,
        line_started: false,
        wide_gap: false,
        next_par_wide: true,
        after_first: false,
        ignore_next_p: false,
        inside_pre: false,
        inside_anchor: false,
        anchor_url: String::new(),
        anchor_text: String::new(),
        list_level: 0,
        list_index: 0,
        list_ordered: false,
    };
    let mut hidden: Option<String> = None;
    for tok in tokenize(html) {
        match tok {
            Tok::Skip => {}
            Tok::Start { name, attrs } => {
                if hidden.is_some() {
                    continue;
                }
                if matches!(name.as_str(), "script" | "style" | "title" | "noembed" | "noframes") {
                    hidden = Some(name);
                    continue;
                }
                if matches!(name.as_str(), "html" | "head" | "body") || name.contains(':') {
                    continue;
                }
                let def = tag_def(&name);
                if !c.inside_pre {
                    c.lfill(def.fill[0]);
                }
                c.push(&name);
                if !c.inside_pre {
                    c.rfill(def.fill[1]);
                }
                c.start_attrs(&name, &attrs);
            }
            Tok::End(name) => {
                if hidden.as_deref() == Some(name.as_str()) {
                    hidden = None;
                    continue;
                }
                if hidden.is_some() || matches!(name.as_str(), "html" | "head" | "body") || is_empty_tag(&name) {
                    continue;
                }
                let def = tag_def(&name);
                if !c.inside_pre {
                    c.lfill(def.fill[2]);
                }
                c.pop(&name);
                if !c.inside_pre {
                    c.rfill(def.fill[3]);
                }
            }
            Tok::Text(t) => {
                if hidden.is_none() {
                    c.text(&decode_entities(&t));
                }
            }
        }
    }
    if c.line_started {
        c.o.new_line();
    }
    if !c.o.any_newlines {
        c.o.out.push_str("\r\n");
    }
    c.o.out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_starting_with_a_multibyte_character_does_not_panic() {
        // An iPhone reply: the HTML part's text starts with a byte order mark.
        let t = html_to_text("\u{feff}<html><body>\u{feff}Hi \u{e9}t\u{e9}<br>there</body></html>");
        assert!(t.contains("Hi \u{e9}t\u{e9}"), "{t:?}");
        assert!(t.contains("there"), "{t:?}");
        let _ = html_to_html("\u{feff}x<b>y</b>\u{2014}");
    }

    #[test]
    fn text_matches_the_lab() {
        let h = text_to_html("reply text\r\n\r\nsent by tests/live/eas_client.py\r\n");
        assert_eq!(
            h,
            "<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n<meta name=\"Generator\" content=\"Microsoft Exchange Server\">\r\n<!-- converted from text -->\r\n<style><!-- .EmailQuote { margin-left: 1pt; padding-left: 4pt; border-left: #800000 2px solid; } --></style></head>\r\n<body>\r\n<font size=\"2\"><span style=\"font-size:10pt;\"><div class=\"PlainText\">reply text<br>\r\n<br>\r\nsent by tests/live/eas_client.py<br>\r\n</div></span></font>\r\n</body>\r\n</html>\r\n"
        );
        let body = |h: &str| h.split("<div class=\"PlainText\">").nth(1).unwrap().split("</div>").next().unwrap().to_owned();
        assert_eq!(body(&text_to_html("no newline at the end")), "no newline at the end");
        assert_eq!(
            body(&text_to_html("a  b\r\n  indented\r\n\ttab\r\n> quoted\r\nlast & <x> \"q\" \u{e9} end \r\nhttp://example.com/path www.example.com me@example.com\r\n\r\n\r\nafter blank\r\n")),
            "a&nbsp; b<br>\r\n&nbsp; indented<br>\r\n&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp; tab<br>\r\n&gt; quoted<br>\r\nlast &amp; &lt;x&gt; &quot;q&quot; \u{e9} end <br>\r\n<a href=\"http://example.com/path\" target=\"_BLANK\">http://example.com/path</a> <a href=\"http://www.example.com\" target=\"_BLANK\">www.example.com</a> me@example.com<br>\r\n<br>\r\n<br>\r\nafter blank<br>\r\n"
        );
    }

    #[test]
    fn html_to_text_matches_the_lab() {
        assert_eq!(
            html_to_text("<html><body><p>one</p><p>two <a href=\"http://x.example/\">link</a><br>line</p><div>d</div><ul><li>a</li><li>b</li></ul><table><tr><td>c</td></tr></table></body></html>"),
            "one\r\n\r\ntwo link<http://x.example/>\r\nline\r\n\r\nd\r\n\r\n  *   a\r\n  *   b\r\n\r\nc\r\n"
        );
        assert_eq!(html_to_text("<p>fragment</p>\r\nplain tail"), "fragment\r\n\r\nplain tail\r\n");
        assert_eq!(
            html_to_text("<!DOCTYPE html>\r\n<html>\r\n<head>\r\n<title>T</title>\r\n<meta charset=\"us-ascii\">\r\n<style>p {color:red}</style>\r\n<script>alert(1)</script>\r\n</head>\r\n<body bgcolor=\"red\">\r\n<!-- c -->\r\n<p style=\"color:red;mso-x:1\" class=\"c\" onclick=\"x()\">styled</p> text with  spaces\r\n and newline <img src=\"http://x/y.png\">\r\n</body>\r\n</html>\r\n"),
            "styled\r\n\r\ntext with spaces and newline [http://x/y.png]\r\n"
        );
    }

    #[test]
    fn html_matches_the_lab() {
        assert_eq!(
            html_to_html("<html><body><p>sent by <b>eas_client</b>: Gr\u{fc}\u{df}e</p></body></html>"),
            "<html>\r\n<head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n</head>\r\n<body>\r\n<p>sent by <b>eas_client</b>: Gr\u{fc}\u{df}e</p>\r\n</body>\r\n</html>\r\n"
        );
        assert_eq!(
            html_to_html("<p>fragment</p>\r\nplain tail"),
            "<html>\r\n<head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n</head>\r\n<body>\r\n<p>fragment</p>\r\nplain tail\r\n</body>\r\n</html>\r\n"
        );
        assert_eq!(
            html_to_html("<html><body><p>one</p><p>two <a href=\"http://x.example/\">link</a><br>line</p><div>d</div><ul><li>a</li><li>b</li></ul><table><tr><td>c</td></tr></table></body></html>"),
            "<html>\r\n<head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n</head>\r\n<body>\r\n<p>one</p>\r\n<p>two <a href=\"http://x.example/\" target=\"_BLANK\">link</a><br>\r\nline</p>\r\n<div>d</div>\r\n<ul>\r\n<li>a</li><li>b</li></ul>\r\n<table>\r\n<tbody>\r\n<tr>\r\n<td>c</td>\r\n</tr>\r\n</tbody>\r\n</table>\r\n</body>\r\n</html>\r\n"
        );
        assert_eq!(
            html_to_html("<!DOCTYPE html>\r\n<html>\r\n<head>\r\n<title>T</title>\r\n<meta charset=\"us-ascii\">\r\n<style>p {color:red}</style>\r\n<script>alert(1)</script>\r\n</head>\r\n<body bgcolor=\"red\">\r\n<!-- c -->\r\n<p style=\"color:red;mso-x:1\" class=\"c\" onclick=\"x()\">styled</p> text with  spaces\r\n and newline <img src=\"http://x/y.png\">\r\n</body>\r\n</html>\r\n"),
            "<html>\r\n<head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n<style>\r\n<!--\r\np\r\n\t{color:red}\r\n-->\r\n</style>\r\n</head>\r\n<body bgcolor=\"red\">\r\n<p class=\"c\" style=\"color:red\">styled</p>\r\ntext with spaces and newline <img src=\"http://x/y.png\">\r\n</body>\r\n</html>\r\n"
        );
    }

    /// Compares the converters with a lab recording: `LAB_BODIES=<dir>/expect.json cargo test -p ex-eas htmlconv::tests::lab_bodies -- --ignored`
    /// (tests/live/eas_client.py bodies, then the mkexpect step reading the Sync answers).
    #[test]
    #[ignore = "needs a lab recording"]
    fn lab_bodies() {
        let Ok(path) = std::env::var("LAB_BODIES") else { return };
        let cases: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let mut bad = 0;
        for c in cases {
            let name = c["name"].as_str().unwrap();
            let body = c["body"].as_str().unwrap();
            let is_html = c["ctype"].as_str().unwrap().starts_with("text/html");
            let (text, html) = if is_html { (html_to_text(body), html_to_html(body)) } else { (body.to_owned(), text_to_html(body)) };
            for (what, got, want) in [("text", text, &c["text"]), ("html", html, &c["html"])] {
                if want.as_str() != Some(got.as_str()) {
                    bad += 1;
                    println!("DIFF {name} {what}\n want {:?}\n got  {:?}", want.as_str(), got);
                }
            }
        }
        assert_eq!(bad, 0);
    }
}
