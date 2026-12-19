//! The RTF body (`AirSyncBase:Type` 3): the compressed RTF Exchange makes of a plain text or HTML body.
//!
//! Checked against the lab's Fetch answers (analysis/live/eas-rtf-lab.txt).

use std::collections::HashMap;

/// The LZFu dictionary every stream starts with (MS-OXRTFCP 2.1.3.1.1).
const PREFIX: &[u8; 207] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \\fmodern \\fscript \\fdecor MS Sans SerifSymbolArial\
Times New RomanCourier{\\colortbl\\red0\\green0\\blue0\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";

const WINDOW: usize = 4096;
const MAX_MATCH: usize = 17;

/// MS-OXRTFCP CRC-32: the usual table, no initial or final inversion.
fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, slot) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
        *slot = c;
    }
    data.iter().fold(0u32, |c, &b| table[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8))
}

/// LZFu compression of an RTF stream: the 16-byte header (compressed size, raw size, "LZFu", CRC) and the tokens.
/// The longest match wins, the oldest of equally long ones; a match is 2 to 17 bytes.
pub fn compress(raw: &[u8]) -> Vec<u8> {
    let mut dict: Vec<u8> = PREFIX.to_vec();
    // Positions in `dict` by their first two bytes, ascending.
    let mut heads: HashMap<[u8; 2], Vec<u32>> = HashMap::new();
    for p in 0..dict.len() - 1 {
        heads.entry([dict[p], dict[p + 1]]).or_default().push(p as u32);
    }
    let mut body: Vec<u8> = Vec::with_capacity(raw.len() / 2 + 16);
    let (mut ctrl, mut bit, mut chunk) = (0u8, 0u8, Vec::<u8>::with_capacity(16));
    let mut push_token = |is_ref: bool, bytes: &[u8], body: &mut Vec<u8>| {
        if is_ref {
            ctrl |= 1 << bit;
        }
        chunk.extend_from_slice(bytes);
        bit += 1;
        if bit == 8 {
            body.push(ctrl);
            body.append(&mut chunk);
            ctrl = 0;
            bit = 0;
        }
    };
    let mut i = 0;
    while i < raw.len() {
        let w = dict.len();
        let (mut best, mut best_pos) = (0usize, 0usize);
        if i + 1 < raw.len()
            && let Some(list) = heads.get(&[raw[i], raw[i + 1]])
        {
            let lo = w.saturating_sub(WINDOW - 1);
            let start = list.partition_point(|&p| (p as usize) < lo);
            for &p in &list[start..] {
                let p = p as usize;
                let mut l = 0;
                while l < MAX_MATCH && i + l < raw.len() {
                    // A match may run into the bytes it is itself producing.
                    let c = if p + l < w { dict[p + l] } else { raw[i + (p + l - w)] };
                    if c != raw[i + l] {
                        break;
                    }
                    l += 1;
                }
                if l > best {
                    (best, best_pos) = (l, p);
                    if l == MAX_MATCH {
                        break;
                    }
                }
            }
        }
        let n = if best >= 2 {
            push_token(true, &((((best_pos % WINDOW) as u16) << 4) | (best as u16 - 2)).to_be_bytes(), &mut body);
            best
        } else {
            push_token(false, &raw[i..=i], &mut body);
            1
        };
        for k in 0..n {
            dict.push(raw[i + k]);
            let p = dict.len() - 1;
            if p >= 1 {
                heads.entry([dict[p - 1], dict[p]]).or_default().push((p - 1) as u32);
            }
        }
        i += n;
    }
    // The end marker: a reference to the write position.
    let w = dict.len();
    push_token(true, &(((w % WINDOW) as u16) << 4).to_be_bytes(), &mut body);
    if bit != 0 {
        body.push(ctrl);
        body.append(&mut chunk);
    }
    let mut out = Vec::with_capacity(body.len() + 16);
    out.extend_from_slice(&(body.len() as u32 + 12).to_le_bytes());
    out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    out.extend_from_slice(b"LZFu");
    out.extend_from_slice(&crc32(&body).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// The inverse of [`compress`] (tests and round trips); `None` for anything that is not a valid LZFu stream.
#[cfg(test)]
pub fn decompress(data: &[u8]) -> Option<Vec<u8>> {
    let word = |o: usize| data.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let (raw_size, sig) = (word(4)?, word(8)?);
    let body = data.get(16..)?;
    if sig == 0x414c_454d {
        return body.get(..raw_size).map(<[u8]>::to_vec);
    }
    if sig != 0x7546_5a4c {
        return None;
    }
    let mut buf = [0u8; WINDOW];
    buf[..PREFIX.len()].copy_from_slice(PREFIX);
    let mut w = PREFIX.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let flags = body[i];
        i += 1;
        for b in 0..8 {
            if flags >> b & 1 == 1 {
                let v = (usize::from(*body.get(i)?) << 8) | usize::from(*body.get(i + 1)?);
                i += 2;
                let (off, len) = (v >> 4, (v & 15) + 2);
                if off == w % WINDOW {
                    return (out.len() == raw_size).then_some(out);
                }
                for k in 0..len {
                    let c = buf[(off + k) % WINDOW];
                    out.push(c);
                    buf[w % WINDOW] = c;
                    w += 1;
                }
            } else {
                let Some(&c) = body.get(i) else { break };
                i += 1;
                out.push(c);
                buf[w % WINDOW] = c;
                w += 1;
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------- RTF writing

/// The Windows-1252 byte of a character, `None` when the code page has none.
fn cp1252(c: char) -> Option<u8> {
    const HIGH: [u16; 32] = [
        0x20AC, 0, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0, 0x017D, 0, 0, 0x2018, 0x2019, 0x201C, 0x201D,
        0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0, 0x017E, 0x0178,
    ];
    let u = c as u32;
    match u {
        0..=0x7f | 0xa0..=0xff => Some(u as u8),
        _ => HIGH.iter().position(|&h| h != 0 && u32::from(h) == u).map(|i| 0x80 + i as u8),
    }
}

/// One character of body text as RtfOutput.EncodeText writes it (code page 1252; a character the code page lacks
/// becomes a `\u` escape, which the code page detection of Exchange would have avoided by choosing another code page).
fn escape_char(c: char, out: &mut String) {
    use std::fmt::Write;
    match c {
        '\\' => out.push_str("\\\\"),
        '{' => out.push_str("\\{"),
        '}' => out.push_str("\\}"),
        '\u{a0}' => out.push_str("\\~"),
        ' '..='~' => out.push(c),
        _ => match cp1252(c) {
            Some(b) => {
                let _ = write!(out, "\\'{b:02X}");
            }
            None => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{}?", *u as i16);
                }
            }
        },
    }
}

const FONTS_WRAPPED: &str = "{\\fonttbl{\\f0\\fswiss\\fcharset0 Times New Roman;}{\\f1\\fswiss\\fcharset2\r\nSymbol;}}\r\n";

/// The RTF of a plain text body.
pub fn text_to_rtf(text: &str) -> Vec<u8> {
    let mut s = String::with_capacity(text.len() + 400);
    s.push_str("{\\rtf1\\ansi\\fbidis\\ansicpg1252\\deff0\\deftab720\\fromtext");
    s.push_str(FONTS_WRAPPED);
    s.push_str("{\\colortbl;\\red192\\green192\\blue192;}\r\n{\\*\\generator Microsoft Exchange Server;}\r\n{\\*\\formatConverter converted from text;}\r\n");
    s.push_str("\\viewkind5\\viewscale100\r\n{\\*\\bkmkstart BM_BEGIN}\\pard\\plain\\f0");
    if !text.is_empty() {
        s.push_str("{\\fs20 ");
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    s.push_str("\\line\r\n");
                }
                '\n' => s.push_str("\\line\r\n"),
                '\t' => {}
                c => escape_char(c, &mut s),
            }
        }
        s.push('}');
    }
    s.push_str("}\r\n");
    s.into_bytes()
}

fn decode_entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{a0}'),
        "copy" => Some('\u{a9}'),
        "reg" => Some('\u{ae}'),
        _ => {
            let n = name.strip_prefix('#')?;
            let v = match n.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => n.parse().ok()?,
            };
            char::from_u32(v)
        }
    }
}

/// An end tag name as the encapsulated markup writes it: `Html`, `Head` and `Body` capitalized, the others upper case.
fn end_tag_name(name: &str) -> String {
    match name {
        "html" | "head" | "body" => {
            let mut c = name.chars();
            c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default()
        }
        _ => name.to_ascii_uppercase(),
    }
}

fn escape_markup(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '\\' | '{' | '}' => {
                out.push('\\');
                out.push(c);
            }
            '\r' | '\n' => out.push(' '),
            c if c.is_ascii() => out.push(c),
            c => escape_char(c, out),
        }
    }
}

/// The RTF of an HTML body: encapsulated HTML (`\fromhtml1`). Every tag is kept in an `\htmltag` group, the text is
/// the visible RTF, and paragraph ends and line breaks carry `\par`/`\line` for readers that ignore the HTML.
// Simple documents are as the lab writes them; formatting groups, lists, tables and
// hyperlink fields are only encapsulated, not translated to RTF paragraph formatting.
///
/// `charset` is the one in the generated `meta` tag: the item's code page (lab: `us-ascii` for the pure ASCII items whose
/// `InternetCPID` is 20127, `utf-8` otherwise).
pub fn html_to_rtf(html: &str, charset: &str) -> Vec<u8> {
    let mut s = String::with_capacity(html.len() * 2 + 500);
    s.push_str("{\\rtf1\\ansi\\fbidis\\ansicpg1252\\deff0\\fromhtml1{\\fonttbl{\\f0\\fswiss\\fcharset0 Times New Roman;}{\\f1\\fswiss\\fcharset2 Symbol;}}\r\n");
    s.push_str("{\\colortbl;\\red192\\green192\\blue192;}\r\n{\\*\\generator Microsoft Exchange Server;}\r\n{\\*\\formatConverter converted from html;}\r\n");
    s.push_str("\\viewkind5\\viewscale100\r\n\\htmlrtf{\\*\\bkmkstart BM_BEGIN}\\htmlrtf0{\\*\\htmltag64}");
    s.push_str(&format!("{{\\*\\htmltag0 <html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset={charset}\"></Head><body>}}\\pard\r\n\\plain\\f0\\htmlrtf"));
    let bytes = html.as_bytes();
    let (mut i, mut in_body, mut in_head, mut pending_space) = (0usize, false, false, false);
    let lower_has_body = html.to_ascii_lowercase().contains("<body");
    in_body |= !lower_has_body;
    let mut text = String::new();
    let flush = |text: &mut String, s: &mut String, pending_space: &mut bool| {
        if text.is_empty() {
            return;
        }
        let mut t = String::new();
        let mut prev_space = *pending_space;
        for c in text.chars() {
            if c.is_whitespace() && c != '\u{a0}' {
                if !prev_space {
                    t.push(' ');
                }
                prev_space = true;
            } else {
                escape_char(c, &mut t);
                prev_space = false;
            }
        }
        *pending_space = prev_space;
        text.clear();
        if !t.trim().is_empty() {
            s.push_str("{\\htmlrtf0 ");
            s.push_str(&t);
            s.push('}');
        }
    };
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if html[i..].starts_with("<!--") {
                i = html[i..].find("-->").map_or(bytes.len(), |e| i + e + 3);
                continue;
            }
            let Some(end) = html[i..].find('>').map(|e| i + e) else { break };
            let tag = &html[i + 1..end];
            i = end + 1;
            let closing = tag.starts_with('/');
            let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
            if name.is_empty() || tag.starts_with('!') || tag.starts_with('?') {
                continue;
            }
            match (name.as_str(), closing) {
                ("body", false) => {
                    in_body = true;
                    in_head = false;
                    continue;
                }
                ("body" | "html", true) | ("html", false) => continue,
                ("head", false) => {
                    in_head = true;
                    continue;
                }
                ("head", true) => {
                    in_head = false;
                    continue;
                }
                ("script" | "style", false) => {
                    // The content is not text.
                    let close = format!("</{name}");
                    i = html[i..].to_ascii_lowercase().find(&close).map_or(bytes.len(), |e| i + e);
                    continue;
                }
                _ => {}
            }
            if in_head || !in_body {
                continue;
            }
            flush(&mut text, &mut s, &mut pending_space);
            s.push_str("{\\*\\htmltag0 ");
            if closing {
                s.push_str("</");
                s.push_str(&end_tag_name(&name));
                s.push('>');
            } else {
                s.push('<');
                escape_markup(tag.trim_end_matches('/').trim_end(), &mut s);
                s.push('>');
            }
            s.push('}');
            let block_end = closing && matches!(name.as_str(), "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "pre");
            if block_end {
                s.push_str("\\htmlrtf\\par\r\n\\htmlrtf0");
                pending_space = true;
            } else if !closing && name == "br" {
                s.push_str("\\htmlrtf{\\line\r\n\\htmlrtf0{\\*\\htmltag0\\par}}\\htmlrtf0");
                pending_space = true;
            }
        } else {
            let end = html[i..].find('<').map_or(bytes.len(), |e| i + e);
            if in_body && !in_head {
                let seg = &html[i..end];
                let mut rest = seg;
                while let Some(a) = rest.find('&') {
                    text.push_str(&rest[..a]);
                    let after = &rest[a + 1..];
                    match after.find(';').filter(|&e| e <= 10).and_then(|e| decode_entity(&after[..e]).map(|c| (c, e))) {
                        Some((c, e)) => {
                            text.push(c);
                            rest = &after[e + 1..];
                        }
                        None => {
                            text.push('&');
                            rest = after;
                        }
                    }
                }
                text.push_str(rest);
            }
            i = end;
        }
    }
    flush(&mut text, &mut s, &mut pending_space);
    s.push_str("\\htmlrtf0{\\*\\htmltag0 </Body>}{\\*\\htmltag0 </Html>}}\r\n");
    s.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lzfu_round_trips_and_has_the_ms_header() {
        for raw in [&b""[..], b"a", b"{\\rtf1\\ansi\\fbidis hello hello hello hello}", &vec![b'x'; 5000], &text_to_rtf("caf\u{e9} \u{20ac} \u{4e2d}\r\n".repeat(300).as_str())] {
            let c = compress(raw);
            assert_eq!(&c[8..12], b"LZFu");
            assert_eq!(u32::from_le_bytes(c[0..4].try_into().unwrap()) as usize, c.len() - 4);
            assert_eq!(u32::from_le_bytes(c[12..16].try_into().unwrap()), crc32(&c[16..]));
            assert_eq!(decompress(&c).as_deref(), Some(raw));
        }
    }

    // The lab's answer for the body "hello zebrafish... " text message (Fetch BodyPreference Type 3, 14.1).
    #[test]
    fn matches_the_lab_stream_for_a_text_body() {
        use base64::Engine;
        let rtf = text_to_rtf("hello zebrafish69981 body text for the search");
        assert_eq!(rtf.len(), 380);
        let lab = "DgEAAHwBAABMWkZ1g00QJWEACmZiaWQEAABjY8BwZzEyNTIA/gND8HRleHQB9wKkA+MCAARjaArAc2V0MCDvB20CgwBQEU0yCoAGtAKAln0KgAjIOwliMTkOwL8JwxZyCjIWcQKAFWIqCbBzCfAEkGF0BbIOUANgc6JvAYAgRXgRwW4YMF0GUnYEkBe2AhByAMB0fQhQbhoxECAFwAWgG2RkmiADUiAQIheyXHYIkOR3awuAZDUdUwTwB0ANF3AwCnEX8mJrbWsGcwGQACAgQk1fQuBFR0lOfQr8AfEL8RAgaGVsCQAgemUKYhhwZgQAaDY5Ocg4MSAG4GR5HMMccPUFsXQhoCASAArAEcAVQgEksA==";
        let mine = base64::engine::general_purpose::STANDARD.encode(compress(&rtf));
        assert_eq!(mine, lab);
    }

    #[test]
    fn text_rtf_escapes() {
        let rtf = String::from_utf8(text_to_rtf("a\tb {x}\\ \u{e9}\u{a0}z\r\n\r\nend")).unwrap();
        assert!(rtf.ends_with("{\\*\\bkmkstart BM_BEGIN}\\pard\\plain\\f0{\\fs20 ab \\{x\\}\\\\ \\'E9\\~z\\line\r\n\\line\r\nend}}\r\n"), "{rtf}");
        assert!(String::from_utf8(text_to_rtf("")).unwrap().ends_with("\\pard\\plain\\f0}\r\n"));
    }

    #[test]
    fn html_rtf_is_encapsulated() {
        let rtf = String::from_utf8(html_to_rtf("<html><body><p>Hello <b>bold</b> &amp; {x}</p></body></html>", "us-ascii")).unwrap();
        assert!(rtf.contains("\\fromhtml1") && rtf.contains("{\\*\\htmltag0 <b>}") && rtf.contains("Hello") && rtf.contains("\\{x\\}"), "{rtf}");
        assert!(rtf.contains("{\\*\\htmltag0 </B>}"));
        assert!(rtf.contains("charset=us-ascii"));
    }
}
