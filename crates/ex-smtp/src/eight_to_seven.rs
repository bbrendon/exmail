//! The 8-bit to 7-bit downconversion the DSN generator applies to the original it puts in a report.
//!

use crate::mime;
use base64::Engine as _;

const MAX_DEPTH: usize = 24;

/// The part (headers, blank line, body) with 8-bit content converted to 7-bit.
pub fn convert(raw: &[u8]) -> Vec<u8> {
    part(raw, false, 0)
}

struct Hdr {
    /// The header lines as they are, with their folded continuations.
    raw: Vec<u8>,
    name: String,
}

fn split_headers(block: &[u8]) -> Vec<Hdr> {
    let mut out: Vec<Hdr> = Vec::new();
    for line in block.split_inclusive(|&b| b == b'\n') {
        if (line.starts_with(b" ") || line.starts_with(b"\t")) && !out.is_empty() {
            out.last_mut().unwrap().raw.extend_from_slice(line);
        } else {
            let name = line.iter().take_while(|&&b| b != b':').map(|b| b.to_ascii_lowercase() as char).collect::<String>();
            out.push(Hdr { raw: line.to_vec(), name: name.trim().to_owned() });
        }
    }
    out
}

fn value(h: &Hdr) -> String {
    let s = String::from_utf8_lossy(&h.raw);
    s.split_once(':').map(|(_, v)| v.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default()
}

/// `EightToSevenBitConverter.Analyse`: (embedded, multipart, use quoted-printable).
fn analyse(content_type: &str) -> (bool, bool, bool) {
    let media = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if media.starts_with("multipart/") {
        return (false, true, true);
    }
    if media == "message/rfc822" {
        return (true, false, true);
    }
    (false, false, media.starts_with("text/") || media.is_empty())
}

fn boundary(content_type: &str) -> Option<String> {
    let lower = content_type.to_ascii_lowercase();
    let at = lower.find("boundary=")? + "boundary=".len();
    let rest = &content_type[at..];
    Some(match rest.strip_prefix('"') {
        Some(q) => q.split('"').next()?.to_owned(),
        None => rest.split([';', ' ', '\t']).next()?.to_owned(),
    })
    .filter(|b| !b.is_empty())
}

/// `embedded_mode` is `EightToSevenBitConverter.Convert` (the body of an embedded message), otherwise the part is
/// handled by the output filter, which only touches the parts that are 8bit or binary.
fn part(raw: &[u8], embedded_mode: bool, depth: usize) -> Vec<u8> {
    let (end, body_at) = mime::header_block(raw);
    if depth > MAX_DEPTH || raw.is_empty() {
        return raw.to_vec();
    }
    let mut headers = split_headers(&raw[..end]);
    let cte_idx = headers.iter().position(|h| h.name == "content-transfer-encoding");
    let ct = headers.iter().find(|h| h.name == "content-type").map(value).unwrap_or_default();
    let (embedded, multipart, use_qp) = analyse(&ct);
    let eight = cte_idx.map(|i| matches!(value(&headers[i]).to_ascii_lowercase().as_str(), "8bit" | "binary")).unwrap_or(false);
    let blank = &raw[end..body_at];
    let body = &raw[body_at..];
    let drop_cte = cte_idx.is_some() && (eight || embedded_mode) && (multipart || embedded);
    let mut new_body: Option<Vec<u8>> = None;
    let mut replace_cte: Option<&str> = None;
    if multipart {
        new_body = Some(multipart_body(body, &ct, embedded_mode, depth));
    } else if embedded {
        new_body = Some(part(body, embedded_mode || eight, depth + 1));
    } else if eight {
        if use_qp {
            replace_cte = Some("quoted-printable");
            new_body = Some(qp_body(body));
        } else {
            replace_cte = Some("base64");
            new_body = Some(base64_body(body));
        }
    }
    if new_body.is_none() && !drop_cte {
        return raw.to_vec();
    }
    let mut out = Vec::with_capacity(raw.len() + 64);
    for h in headers.drain(..) {
        if h.name == "content-transfer-encoding" {
            if drop_cte {
                continue;
            }
            if let Some(enc) = replace_cte {
                out.extend_from_slice(format!("Content-Transfer-Encoding: {enc}\r\n").as_bytes());
                continue;
            }
        }
        out.extend_from_slice(&h.raw);
    }
    out.extend_from_slice(blank);
    out.extend_from_slice(&new_body.unwrap_or_else(|| body.to_vec()));
    out
}

/// A multipart body with every child converted; the preamble, the delimiters and the epilogue stay.
fn multipart_body(body: &[u8], content_type: &str, embedded_mode: bool, depth: usize) -> Vec<u8> {
    let Some(b) = boundary(content_type) else { return body.to_vec() };
    let delim = format!("--{b}");
    let mut out = Vec::with_capacity(body.len());
    let mut child: Vec<u8> = Vec::new();
    let mut in_child = false;
    for line in body.split_inclusive(|&c| c == b'\n') {
        let t = line.strip_suffix(b"\n").unwrap_or(line);
        let t = t.strip_suffix(b"\r").unwrap_or(t);
        let is_delim = t == delim.as_bytes();
        let is_close = t == format!("{delim}--").as_bytes();
        if is_delim || is_close {
            if in_child {
                // The line break before a delimiter belongs to the delimiter.
                let (content, eol) = match child.strip_suffix(b"\r\n") {
                    Some(c) => (c, &b"\r\n"[..]),
                    None => match child.strip_suffix(b"\n") {
                        Some(c) => (c, &b"\n"[..]),
                        None => (&child[..], &b""[..]),
                    },
                };
                out.extend_from_slice(&part(content, embedded_mode, depth + 1));
                out.extend_from_slice(eol);
                child.clear();
            }
            in_child = is_delim;
            out.extend_from_slice(line);
        } else if in_child {
            child.extend_from_slice(line);
        } else {
            out.extend_from_slice(line);
        }
    }
    if in_child {
        out.extend_from_slice(&part(&child, embedded_mode, depth + 1));
    }
    out
}

/// Quoted-printable (`QPEncoder`): lines of at most 76 characters, line breaks kept as CRLF.
pub fn qp_body(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + body.len() / 8);
    let mut lines: Vec<&[u8]> = body.split(|&b| b == b'\n').collect();
    let ends_with_break = body.ends_with(b"\n");
    if ends_with_break {
        lines.pop();
    }
    let n = lines.len();
    for (i, line) in lines.into_iter().enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        qp_line(line, &mut out);
        if i + 1 < n || ends_with_break {
            out.extend_from_slice(b"\r\n");
        }
    }
    out
}

pub fn qp_line(line: &[u8], out: &mut Vec<u8>) {
    let mut cur = 0usize;
    for (i, &b) in line.iter().enumerate() {
        let last = i + 1 == line.len();
        let plain = (33..=126).contains(&b) && b != b'=' || (b == b' ' || b == b'\t') && !last;
        let piece = if plain { vec![b] } else { format!("={b:02X}").into_bytes() };
        if cur + piece.len() > 75 - usize::from(!last) {
            out.extend_from_slice(b"=\r\n");
            cur = 0;
        }
        cur += piece.len();
        out.extend_from_slice(&piece);
    }
}

fn base64_body(body: &[u8]) -> Vec<u8> {
    let enc = base64::engine::general_purpose::STANDARD.encode(body);
    let mut out = Vec::with_capacity(enc.len() + enc.len() / 38 + 2);
    for chunk in enc.as_bytes().chunks(76) {
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_bit_text_becomes_quoted_printable_and_binary_base64() {
        let m = "From: a@x.test\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\ncaf\u{e9}\r\nline\r\n";
        let out = String::from_utf8(convert(m.as_bytes())).unwrap();
        assert!(out.contains("Content-Transfer-Encoding: quoted-printable\r\n\r\ncaf=C3=A9\r\nline\r\n"), "{out}");
        let m = "Content-Type: application/octet-stream\r\nContent-Transfer-Encoding: binary\r\n\r\nabc";
        assert_eq!(String::from_utf8(convert(m.as_bytes())).unwrap(), "Content-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\nYWJj\r\n");
    }

    #[test]
    fn seven_bit_messages_stay_as_they_are() {
        let m = b"Subject: s\r\nContent-Transfer-Encoding: 7bit\r\n\r\nplain\r\n";
        assert_eq!(convert(m), m);
    }

    #[test]
    fn multipart_children_are_converted_one_by_one_and_the_envelope_header_goes() {
        let m = "Content-Type: multipart/mixed; boundary=\"b\"\r\nContent-Transfer-Encoding: 8bit\r\n\r\npre\r\n--b\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: 8bit\r\n\r\n\u{fc}\r\n--b\r\nContent-Type: text/plain\r\n\r\nascii\r\n--b--\r\nepi\r\n";
        let out = String::from_utf8(convert(m.as_bytes())).unwrap();
        assert!(!out.contains("8bit"), "{out}");
        assert!(out.starts_with("Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\npre\r\n--b\r\n"), "{out}");
        assert!(out.contains("quoted-printable\r\n\r\n=C3=BC\r\n--b\r\nContent-Type: text/plain\r\n\r\nascii\r\n--b--\r\nepi\r\n"), "{out}");
    }
}
