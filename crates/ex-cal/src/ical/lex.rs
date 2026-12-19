//! iCalendar content lines (RFC 5545 3.1): unfolding, parsing, escaping, folding.

use crate::error::{Error, Result};

/// A property parameter. Names are upper-cased; values have their quotes removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub values: Vec<String>,
}

/// A content line. `name` is upper-cased; `value` is the raw value (TEXT values still escaped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    pub name: String,
    pub params: Vec<Param>,
    pub value: String,
}

impl Property {
    pub fn new(name: &str, value: impl Into<String>) -> Property {
        Property { name: name.to_ascii_uppercase(), params: vec![], value: value.into() }
    }
    /// A property with a TEXT value (escaped on the way in).
    pub fn text(name: &str, value: &str) -> Property {
        Property::new(name, escape_text(value))
    }
    pub fn with_param(mut self, name: &str, value: impl Into<String>) -> Property {
        self.params.push(Param { name: name.to_ascii_uppercase(), values: vec![value.into()] });
        self
    }
    pub fn with_params(mut self, name: &str, values: Vec<String>) -> Property {
        self.params.push(Param { name: name.to_ascii_uppercase(), values });
        self
    }
    /// First value of a parameter.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|p| p.name.eq_ignore_ascii_case(name)).and_then(|p| p.values.first()).map(String::as_str)
    }
    pub fn param_values(&self, name: &str) -> Vec<&str> {
        self.params.iter().filter(|p| p.name.eq_ignore_ascii_case(name)).flat_map(|p| p.values.iter().map(String::as_str)).collect()
    }
    /// The value as unescaped TEXT.
    pub fn text_value(&self) -> String {
        unescape_text(&self.value)
    }
}

/// A component (`BEGIN:x` ... `END:x`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Component {
    pub name: String,
    pub props: Vec<Property>,
    pub children: Vec<Component>,
}

impl Component {
    pub fn new(name: &str) -> Component {
        Component { name: name.to_ascii_uppercase(), props: vec![], children: vec![] }
    }
    pub fn prop(&self, name: &str) -> Option<&Property> {
        self.props.iter().find(|p| p.name.eq_ignore_ascii_case(name))
    }
    pub fn props_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Property> {
        self.props.iter().filter(move |p| p.name.eq_ignore_ascii_case(name))
    }
    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Component> {
        self.children.iter().filter(move |c| c.name.eq_ignore_ascii_case(name))
    }
}

pub const MAX_INPUT: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 8;
const MAX_LINES: usize = 200_000;

pub fn escape_text(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => o.push_str("\\\\"),
            ';' => o.push_str("\\;"),
            ',' => o.push_str("\\,"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                o.push_str("\\n");
            }
            '\n' => o.push_str("\\n"),
            c => o.push(c),
        }
    }
    o
}

pub fn unescape_text(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('n') | Some('N') => o.push('\n'),
            Some(x) => o.push(x),
            None => o.push('\\'),
        }
    }
    o
}

/// RFC 6868 caret encoding of parameter values.
fn caret_decode(s: &str) -> String {
    if !s.contains('^') {
        return s.to_owned();
    }
    let mut o = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '^' {
            match it.peek() {
                Some('n') => {
                    o.push('\n');
                    it.next();
                }
                Some('^') => {
                    o.push('^');
                    it.next();
                }
                Some('\'') => {
                    o.push('"');
                    it.next();
                }
                _ => o.push('^'),
            }
        } else {
            o.push(c);
        }
    }
    o
}

fn caret_encode(s: &str) -> String {
    s.replace('^', "^^").replace('\n', "^n").replace('\r', "").replace('"', "^'")
}

/// Splits the text into logical lines (unfolded). Accepts CRLF, LF and lone CR.
fn unfold(text: &str) -> Vec<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        // Some producers use bare CR as a line break.
        for piece in raw.split('\r') {
            if (piece.starts_with(' ') || piece.starts_with('\t')) && !lines.is_empty() {
                lines.last_mut().unwrap().push_str(&piece[1..]);
            } else {
                lines.push(piece.to_owned());
            }
        }
    }
    lines
}

fn parse_line(line: &str) -> Option<Property> {
    // Name: up to the first ':' or ';'.
    let name_end = line.find([':', ';'])?;
    let name = line[..name_end].trim();
    if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == '"') {
        return None;
    }
    let mut params = vec![];
    let mut rest = &line[name_end..];
    loop {
        if let Some(v) = rest.strip_prefix(':') {
            return Some(Property { name: name.to_ascii_uppercase(), params, value: v.to_owned() });
        }
        let r = rest.strip_prefix(';')?;
        let eq = r.find(['=', ':', ';']);
        let (pname, after) = match eq {
            Some(i) if r.as_bytes()[i] == b'=' => (&r[..i], &r[i + 1..]),
            // `;FOO` without value (vCard 2.1 style): keep as a flag.
            Some(i) => {
                params.push(Param { name: r[..i].trim().to_ascii_uppercase(), values: vec![] });
                rest = &r[i..];
                continue;
            }
            None => return None,
        };
        // Values: comma separated, optionally quoted.
        let mut values = vec![];
        let mut cur = String::new();
        let mut quoted = false;
        let mut was_quoted = false;
        let mut end = after.len();
        for (i, c) in after.char_indices() {
            match c {
                '"' => {
                    quoted = !quoted;
                    was_quoted = true;
                }
                ',' if !quoted => {
                    values.push(caret_decode(&std::mem::take(&mut cur)));
                }
                ';' | ':' if !quoted => {
                    end = i;
                    break;
                }
                c => cur.push(c),
            }
        }
        let _ = was_quoted;
        values.push(caret_decode(&cur));
        params.push(Param { name: pname.trim().to_ascii_uppercase(), values });
        rest = &after[end..];
        if rest.is_empty() {
            return None;
        }
    }
}

/// Parses text into top-level components (normally one `VCALENDAR`). Tolerates the usual sins of real mail:
/// LF-only or CR-only lines, a BOM, missing `END:` lines, blank lines and junk lines, lower-case names,
/// quoted and unquoted parameter values. Errors only for input that is not iCalendar at all (no `BEGIN:`), is
/// larger than [`MAX_INPUT`] or nests deeper than 8 levels.
pub fn parse(text: &str) -> Result<Vec<Component>> {
    if text.len() > MAX_INPUT {
        return Err(Error::parse("iCalendar data too large"));
    }
    let lines = unfold(text);
    if lines.len() > MAX_LINES {
        return Err(Error::parse("iCalendar data has too many lines"));
    }
    let mut stack: Vec<Component> = vec![];
    let mut done: Vec<Component> = vec![];
    for line in &lines {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let Some(p) = parse_line(line) else { continue };
        match p.name.as_str() {
            "BEGIN" => {
                if stack.len() >= MAX_DEPTH {
                    return Err(Error::parse("iCalendar components nested too deeply"));
                }
                stack.push(Component::new(p.value.trim()));
            }
            "END" => {
                let name = p.value.trim().to_ascii_uppercase();
                // Close up to the matching component (tolerates missing END lines).
                if stack.iter().any(|c| c.name == name) {
                    while let Some(c) = stack.pop() {
                        let matched = c.name == name;
                        match stack.last_mut() {
                            Some(parent) => parent.children.push(c),
                            None => done.push(c),
                        }
                        if matched {
                            break;
                        }
                    }
                }
            }
            _ => {
                if let Some(c) = stack.last_mut() {
                    c.props.push(p);
                }
            }
        }
    }
    while let Some(c) = stack.pop() {
        match stack.last_mut() {
            Some(parent) => parent.children.push(c),
            None => done.push(c),
        }
    }
    if done.is_empty() {
        return Err(Error::parse("no BEGIN: line: not iCalendar data"));
    }
    Ok(done)
}

fn fold_into(out: &mut String, line: &str) {
    let mut len = 0;
    for c in line.chars() {
        let l = c.len_utf8();
        if len + l > 75 {
            out.push_str("\r\n ");
            len = 1;
        }
        out.push(c);
        len += l;
    }
    out.push_str("\r\n");
}

fn format_param_value(v: &str) -> String {
    let v = caret_encode(v);
    if v.contains([';', ':', ',']) { format!("\"{v}\"") } else { v }
}

pub fn format_property(p: &Property) -> String {
    let mut line = p.name.clone();
    for param in &p.params {
        line.push(';');
        line.push_str(&param.name);
        if !param.values.is_empty() {
            line.push('=');
            line.push_str(&param.values.iter().map(|v| format_param_value(v)).collect::<Vec<_>>().join(","));
        }
    }
    line.push(':');
    // A raw value must not contain line breaks.
    line.push_str(&p.value.replace(['\r', '\n'], " "));
    line
}

fn write_component(out: &mut String, c: &Component) {
    fold_into(out, &format!("BEGIN:{}", c.name));
    for p in &c.props {
        fold_into(out, &format_property(p));
    }
    for ch in &c.children {
        write_component(out, ch);
    }
    fold_into(out, &format!("END:{}", c.name));
}

/// Serialises a component with CRLF line ends and 75-octet folding.
pub fn write(c: &Component) -> String {
    let mut out = String::new();
    write_component(&mut out, c);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfolds_and_parses_params() {
        let text = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:Hello\r\n  world\r\nATTENDEE;CN=\"Doe, Jane\";ROLE=REQ-PARTICIPANT;RSVP=TRUE:mailto:jane@x.test\r\nDESCRIPTION:a\\nb\\, c\\; d\\\\e\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let c = &parse(text).unwrap()[0];
        let ev = &c.children[0];
        assert_eq!(ev.prop("SUMMARY").unwrap().value, "Hello world");
        let a = ev.prop("attendee").unwrap();
        assert_eq!(a.param("CN"), Some("Doe, Jane"));
        assert_eq!(a.param("ROLE"), Some("REQ-PARTICIPANT"));
        assert_eq!(a.value, "mailto:jane@x.test");
        assert_eq!(ev.prop("DESCRIPTION").unwrap().text_value(), "a\nb, c; d\\e");
    }

    #[test]
    fn colon_in_quoted_param_and_value() {
        let c = &parse("BEGIN:X\nORGANIZER;CN=\"A:B;C\";SENT-BY=\"mailto:s@x.test\":mailto:o@x.test\nURL:http://x.test:80/a\nEND:X\n").unwrap()[0];
        let o = c.prop("ORGANIZER").unwrap();
        assert_eq!(o.param("CN"), Some("A:B;C"));
        assert_eq!(o.param("SENT-BY"), Some("mailto:s@x.test"));
        assert_eq!(o.value, "mailto:o@x.test");
        assert_eq!(c.prop("URL").unwrap().value, "http://x.test:80/a");
    }

    #[test]
    fn tolerates_bad_input() {
        // BOM, LF line ends, lower-case names, junk lines, missing END of inner component, stray END.
        let c = &parse("\u{feff}begin:vcalendar\nversion:2.0\n\nthis is junk\nbegin:vevent\nuid:1\nEND:VTODO\nend:vcalendar\n").unwrap()[0];
        assert_eq!(c.name, "VCALENDAR");
        assert_eq!(c.children[0].prop("UID").unwrap().value, "1");
        assert!(parse("hello world").is_err());
        assert!(parse("").is_err());
        // Missing END of everything.
        let c = &parse("BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:2\n").unwrap()[0];
        assert_eq!(c.children[0].prop("UID").unwrap().value, "2");
        // Bare CR line ends.
        let c = &parse("BEGIN:A\rX:1\rEND:A\r").unwrap()[0];
        assert_eq!(c.prop("X").unwrap().value, "1");
        // Deep nesting is refused.
        let deep: String = (0..20).map(|i| format!("BEGIN:C{i}\n")).collect();
        assert!(parse(&deep).is_err());
        assert!(parse(&"A".repeat(MAX_INPUT + 1)).is_err());
    }

    #[test]
    fn folds_at_75_octets_on_char_boundaries() {
        let mut c = Component::new("VEVENT");
        c.props.push(Property::text("SUMMARY", &"é".repeat(100)));
        c.props.push(Property::text("DESCRIPTION", &format!("{}\nline,two;", "x".repeat(200))));
        let s = write(&c);
        for l in s.split("\r\n") {
            assert!(l.len() <= 75, "{} bytes: {l}", l.len());
        }
        let back = &parse(&s).unwrap()[0];
        assert_eq!(back.prop("SUMMARY").unwrap().text_value(), "é".repeat(100));
        assert_eq!(back.prop("DESCRIPTION").unwrap().text_value(), format!("{}\nline,two;", "x".repeat(200)));
    }

    #[test]
    fn params_round_trip_with_quoting_and_carets() {
        let p = Property::new("ATTENDEE", "mailto:a@x.test").with_param("CN", "Doe, \"J\" ^ Jane").with_params("DELEGATED-TO", vec!["mailto:b@x.test".into(), "mailto:c@x.test".into()]);
        let mut c = Component::new("VEVENT");
        c.props.push(p.clone());
        let back = &parse(&write(&c)).unwrap()[0];
        let q = back.prop("ATTENDEE").unwrap();
        assert_eq!(q.param("CN"), Some("Doe, \"J\" ^ Jane"));
        assert_eq!(q.param_values("DELEGATED-TO"), vec!["mailto:b@x.test", "mailto:c@x.test"]);
    }

    #[test]
    fn escape_round_trip() {
        let s = "a;b,c\\d\r\ne\nf";
        assert_eq!(unescape_text(&escape_text(s)), "a;b,c\\d\ne\nf");
    }
}
