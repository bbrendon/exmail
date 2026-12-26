//! HTML to text of a stored text (`DataConversionUtils.ConvertHtmlToText`), shared by OWA's options and the shell cmdlets that derive a
//! text from an HTML (`Set-MailboxMessageConfiguration -SignatureHtml`).

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => ent
                .strip_prefix('#')
                .and_then(|n| if let Some(h) = n.strip_prefix(['x', 'X']) { u32::from_str_radix(h, 16).ok() } else { n.parse().ok() })
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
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

/// `DataConversionUtils.ConvertHtmlToText` (`HtmlToText`): tags go, paragraphs are separated by an empty line, `<br>` is a
/// line break, list items get a bullet; the text always ends with a line break.
pub fn html_to_text(html: &str) -> String {
    html_to_text_gap(html, 2)
}

/// `TextConverterHelper.HtmlToText(html, shouldUseNarrowGapForPTagHtmlToTextConversion: true)`: paragraphs are one line break apart.
pub fn html_to_text_narrow(html: &str) -> String {
    html_to_text_gap(html, 1)
}

fn html_to_text_gap(html: &str, para_gap: usize) -> String {
    struct St {
        out: String,
        text: String,
        pending: usize,
        bullet: bool,
    }
    impl St {
        fn flush(&mut self) {
            let t = decode_entities(&self.text);
            let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
            self.text.clear();
            if t.is_empty() {
                return;
            }
            if !self.out.is_empty() {
                for _ in 0..self.pending.max(1) {
                    self.out.push_str("\r\n");
                }
            }
            if std::mem::take(&mut self.bullet) {
                self.out.push_str("  *   ");
            }
            self.out.push_str(&t);
            self.pending = 0;
        }
        fn gap(&mut self, n: usize) {
            self.flush();
            self.pending = self.pending.max(n);
        }
    }
    let mut st = St { out: String::new(), text: String::new(), pending: 0, bullet: false };
    let (mut i, bytes) = (0, html.as_bytes());
    let mut skip_until: Option<&str> = None;
    while i < bytes.len() {
        if bytes[i] == b'<' && bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'/' || *c == b'!') {
            let Some(end) = html[i..].find('>') else { break };
            let tag = &html[i + 1..i + end];
            let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
            let closing = tag.starts_with('/');
            i += end + 1;
            if let Some(until) = skip_until {
                if closing && name == until {
                    skip_until = None;
                }
                continue;
            }
            if !closing && matches!(name.as_str(), "head" | "style" | "script" | "title") {
                st.flush();
                skip_until = Some(match name.as_str() {
                    "head" => "head",
                    "style" => "style",
                    "script" => "script",
                    _ => "title",
                });
                continue;
            }
            match (name.as_str(), closing) {
                ("br", _) | ("div" | "tr", false) | ("tr", true) | ("li", true) | ("ul" | "ol", _) => st.gap(1),
                ("p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "table" | "blockquote", true) => st.gap(para_gap),
                ("p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => st.gap(if st.out.is_empty() { 0 } else { para_gap }),
                ("li", false) => {
                    st.gap(1);
                    st.bullet = true;
                }
                _ => {}
            }
        } else {
            let c = html[i..].chars().next().unwrap_or(' ');
            if skip_until.is_none() {
                st.text.push(c);
            }
            i += c.len_utf8();
        }
    }
    st.flush();
    let mut out = st.out;
    while out.ends_with(' ') || out.ends_with('\n') || out.ends_with('\r') {
        out.pop();
    }
    out.push_str("\r\n");
    out
}

// ---- the signature of `Set-MailboxMessageConfiguration` ------------------------------------------------------------------------------

/// `TextConverterHelper.SanitizeHtml`: scripts and active content go; Exchange's converter answers a document
/// (`<html>`, `<body>`, CRLF line ends). An empty text stays empty.
// exmail applies OWA's body filter (`htmlfilter`) and the
// document frame the lab shows for a fragment (lab 2026-12-22: `<html>\r\n<body>\r\n...\r\n</body>\r\n</html>\r\n`, no empty lines).
pub fn sanitize_html(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let clean = crate::htmlfilter::filter_stored(s);
    // The converter writes one CRLF between its lines and no empty lines (lab: a removed `<script>` leaves none behind).
    let lines = |t: &str| t.replace("\r\n", "\n").split('\n').filter(|l| !l.trim().is_empty()).map(str::to_owned).collect::<Vec<_>>().join("\r\n");
    if clean.to_ascii_lowercase().contains("<html") {
        return format!("{}\r\n", lines(&clean));
    }
    format!("<html>\r\n<body>\r\n{}\r\n</body>\r\n</html>\r\n", lines(&clean))
}

/// `TextConverterHelper.RemoveHiddenSpans`: the `<span id="dataURI" style="display:none">text</span>` elements (both attributes in any order,
/// quotes either kind, case ignored, no markup inside) go.
pub fn remove_hidden_spans(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let has = |tag: &str, a: &str, v: &str| tag.contains(&format!("{a}=\"{v}\"")) || tag.contains(&format!("{a}='{v}'"));
    let (mut out, mut at) = (String::with_capacity(html.len()), 0);
    while let Some(i) = lower[at..].find("<span").map(|i| i + at) {
        let Some(gt) = lower[i..].find('>').map(|g| g + i) else { break };
        let tag = &lower[i + 5..gt];
        let body_end = lower[gt + 1..].find('<').map(|l| l + gt + 1);
        let hidden = has(tag, "id", "datauri") && has(tag, "style", "display:none") && !tag.contains('<') && body_end.is_some_and(|e| lower[e..].starts_with("</span>"));
        out.push_str(&html[at..i]);
        if hidden {
            at = body_end.map_or(gt + 1, |e| e + "</span>".len());
        } else {
            out.push_str(&html[i..gt + 1]);
            at = gt + 1;
        }
    }
    out.push_str(&html[at..]);
    out
}

/// `TextConverterHelper.TextToHtml` (`TextToHtml` with `OutputHtmlFragment`) as the lab writes it for a signature text.
pub fn text_to_html(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let esc = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let lines = esc.replace("\r\n", "\n").replace('\r', "\n").split('\n').collect::<Vec<_>>().join("<br>\r\n");
    format!("<div class=\"BodyFragment\">\r\n<font size=\"2\"><span style=\"font-size:10pt;\"><div class=\"PlainText\">{lines}</div></span></font>\r\n</div>\r\n")
}

/// What `SetMailboxMessageConfiguration.StampChangesOnXsoObject` stores for the signature members the cmdlet changed: the sanitized
/// `SignatureHtml` and, when `SignatureText` was not given, the text of it; or, for `SignatureText` alone, its HTML.
/// Returns the final `(SignatureHtml, SignatureText)` to store, each only when it changes.
pub fn stamp_signature(html: Option<&str>, text: Option<&str>) -> (Option<String>, Option<String>) {
    match (html, text) {
        (Some(h), t) => {
            let h = sanitize_html(h);
            let t = t.map_or_else(
                || {
                    let visible = remove_hidden_spans(&h);
                    Some(if visible.is_empty() { String::new() } else { html_to_text_narrow(&visible) })
                },
                |t| Some(t.to_owned()),
            );
            (Some(h), t)
        }
        (None, Some(t)) => (Some(text_to_html(t)), None),
        (None, None) => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_event_handlers_and_style_are_removed() {
        let h = sanitize_html("<div onclick=\"x()\" style=\"color:red;background:url(http://e/x.png);behavior:url(a.htc)\" onmouseover=y()>A<script>alert(1)</script><style>p{color:red}</style><iframe src=x></iframe><a href=\"javascript:evil()\">j</a><a href=\"http://ok.example/\">ok</a></div>");
        assert_eq!(h, "<html>\r\n<body>\r\n<div style=\"color:red\">A<a>j</a><a href=\"http://ok.example/\">ok</a></div>\r\n</body>\r\n</html>\r\n");
        assert_eq!(sanitize_html(""), "");
        for bad in ["onclick", "onmouseover", "script", "<style", "iframe", "javascript", "url(", "behavior"] {
            assert!(!h.contains(bad), "{bad}: {h:?}");
        }
    }

    #[test]
    fn a_text_alone_is_the_lab_fragment_and_hidden_spans_go() {
        assert_eq!(
            text_to_html("line1 <b>x</b> & y\r\nline2"),
            "<div class=\"BodyFragment\">\r\n<font size=\"2\"><span style=\"font-size:10pt;\"><div class=\"PlainText\">line1 &lt;b&gt;x&lt;/b&gt; &amp; y<br>\r\nline2</div></span></font>\r\n</div>\r\n"
        );
        assert_eq!(remove_hidden_spans("a<span style='display:none' id=\"dataURI\">x</span>b<span>c</span>"), "ab<span>c</span>");
        let (h, t) = stamp_signature(Some("<b>both</b><script>1</script>"), Some("mine"));
        assert_eq!((h.as_deref().map(|h| h.contains("<b>both</b>")), t.as_deref()), (Some(true), Some("mine")));
        assert_eq!(stamp_signature(None, None), (None, None));
    }
}
