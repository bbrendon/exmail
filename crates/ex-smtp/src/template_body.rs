//! The body of a message a MAPI client saved as an associated message (a rule's reply template): it has no MIME blob, the
//! body lives in the property overlay as PidTagBody (0x1000), PidTagHtml (0x1013) or PidTagRtfCompressed (0x1009).
//!

/// Largest uncompressed RTF taken: pictures pasted into a Rich Text message are part of it, as hexadecimal digits.
const MAX_RTF: usize = 48 << 20;

/// The LZFu dictionary every stream starts with (MS-OXRTFCP 2.1.3.1.1).
const PREFIX: &[u8; 207] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \\fmodern \\fscript \\fdecor MS Sans SerifSymbolArial\
Times New RomanCourier{\\colortbl\\red0\\green0\\blue0\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";
const WINDOW: usize = 4096;

/// The RTF inside PidTagRtfCompressed (MS-OXRTFCP): `None` for anything that is not a valid stream or is too big.
// The store's RTF decompression behind `Body.RawFormat == ApplicationRtf`.
pub fn rtf_decompress(data: &[u8]) -> Option<Vec<u8>> {
    let word = |o: usize| data.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let (raw_size, sig) = (word(4)?, word(8)?);
    if raw_size > MAX_RTF {
        return None;
    }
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
    // Two bytes give at most 17, so a small stream cannot ask for a big buffer.
    let mut out = Vec::with_capacity(raw_size.min(body.len().saturating_mul(9)));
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
            if out.len() > raw_size {
                return None;
            }
        }
    }
    None
}

pub(crate) fn cp1252(b: u8) -> char {
    const HIGH: [u16; 32] = [
        0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x8D, 0x017D, 0x8F, 0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022,
        0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D, 0x017E, 0x0178,
    ];
    if (0x80..0xA0).contains(&b) { char::from_u32(u32::from(HIGH[usize::from(b - 0x80)])).unwrap_or('?') } else { char::from(b) }
}

/// An HTML body as bytes: UTF-8 when it is valid, else Windows-1252.
pub fn html_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => bytes.iter().map(|b| cp1252(*b)).collect(),
    }
}

/// The body an RTF document carries: the HTML or the text it encapsulates (`\fromhtml`, `\fromtext`, MS-OXRTFEX), else the
/// document converted to HTML. The flag says whether it is HTML.
pub fn rtf_body(rtf: &[u8]) -> (bool, String) {
    if !encapsulates(rtf) {
        return (true, crate::rtf_html::to_html(rtf));
    }
    encapsulated(rtf)
}

/// The plain text of a document `rtf_body` converted to HTML itself; `None` when it encapsulates HTML or text.
pub fn rtf_text(rtf: &[u8]) -> Option<String> {
    (!encapsulates(rtf)).then(|| crate::rtf_html::to_text(rtf))
}

fn encapsulates(rtf: &[u8]) -> bool {
    rtf[..rtf.len().min(4096)].windows(9).any(|w| w == b"\\fromhtml" || w == b"\\fromtext")
}

fn encapsulated(rtf: &[u8]) -> (bool, String) {
    #[derive(Clone, Copy)]
    struct St {
        skip: bool,
        uc: usize,
        htmlrtf: bool,
    }
    let html = rtf.windows(9).any(|w| w == b"\\fromhtml");
    let mut out = String::new();
    let mut stack: Vec<St> = Vec::new();
    let mut st = St { skip: false, uc: 1, htmlrtf: false };
    let mut star = false;
    let mut fallback = 0usize;
    let mut i = 0;
    while i < rtf.len() {
        let c = rtf[i];
        i += 1;
        match c {
            b'{' => {
                if stack.len() < 1000 {
                    stack.push(st);
                }
                star = false;
            }
            b'}' => {
                if let Some(s) = stack.pop() {
                    st = s;
                }
            }
            b'\r' | b'\n' => {}
            b'\\' => {
                let Some(&n) = rtf.get(i) else { break };
                i += 1;
                let mut text = |ch: char, st: &St, fallback: &mut usize| {
                    if *fallback > 0 {
                        *fallback -= 1;
                    } else if !st.skip && !(html && st.htmlrtf) {
                        out.push(ch);
                    }
                };
                match n {
                    b'\\' | b'{' | b'}' => text(char::from(n), &st, &mut fallback),
                    b'~' => text('\u{a0}', &st, &mut fallback),
                    b'_' => text('-', &st, &mut fallback),
                    b'*' => star = true,
                    b'\'' => {
                        let hex = rtf.get(i..i + 2).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                        i += 2;
                        if let Some(b) = hex {
                            text(cp1252(b), &st, &mut fallback);
                        }
                    }
                    b'a'..=b'z' | b'A'..=b'Z' => {
                        let start = i - 1;
                        while i < rtf.len() && rtf[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                        let word = std::str::from_utf8(&rtf[start..i]).unwrap_or_default();
                        let neg = rtf.get(i) == Some(&b'-');
                        let ds = i + usize::from(neg);
                        let mut j = ds;
                        while j < rtf.len() && rtf[j].is_ascii_digit() && j - ds < 10 {
                            j += 1;
                        }
                        let param = std::str::from_utf8(&rtf[ds..j]).ok().and_then(|d| d.parse::<i64>().ok()).map(|v| if neg { -v } else { v });
                        i = j;
                        if rtf.get(i) == Some(&b' ') {
                            i += 1;
                        }
                        let was_star = std::mem::take(&mut star);
                        if was_star && !(html && word == "htmltag") {
                            st.skip = true;
                        }
                        match word {
                            "fonttbl" | "colortbl" | "stylesheet" | "info" | "pict" | "object" | "header" | "footer" | "headerl" | "headerr" | "footerl" | "footerr" | "generator"
                            | "listtable" | "listoverridetable" | "rsidtbl" | "themedata" | "colorschememapping" | "datastore" | "latentstyles" | "filetbl" | "xmlnstbl"
                            | "fldinst" | "mhtmltag" => st.skip = true,
                            "uc" => st.uc = param.unwrap_or(1).clamp(0, 8) as usize,
                            "htmlrtf" => st.htmlrtf = param != Some(0),
                            "par" if !html => text('\n', &st, &mut fallback),
                            "line" => text('\n', &st, &mut fallback),
                            "tab" => text('\t', &st, &mut fallback),
                            "emdash" => text('\u{2014}', &st, &mut fallback),
                            "endash" => text('\u{2013}', &st, &mut fallback),
                            "bullet" => text('\u{2022}', &st, &mut fallback),
                            "lquote" => text('\u{2018}', &st, &mut fallback),
                            "rquote" => text('\u{2019}', &st, &mut fallback),
                            "ldblquote" => text('\u{201C}', &st, &mut fallback),
                            "rdblquote" => text('\u{201D}', &st, &mut fallback),
                            "u" => {
                                if let Some(v) = param {
                                    let cu = if v < 0 { v + 65536 } else { v } as u32;
                                    text(char::from_u32(cu).unwrap_or('?'), &st, &mut fallback);
                                    fallback = st.uc;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            _ => {
                if fallback > 0 {
                    fallback -= 1;
                } else if !st.skip && !(html && st.htmlrtf) {
                    out.push(cp1252(c));
                }
            }
        }
    }
    (html, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtf_text_keeps_paragraphs_escapes_and_unicode() {
        let rtf = br"{\rtf1\ansi{\fonttbl{\f0 Arial;}}\uc1 Hello \'e9t\'e9\par\u8364? done{\*\generator x;}}";
        assert_eq!(encapsulated(rtf), (false, "Hello \u{e9}t\u{e9}\n\u{20ac} done".to_owned()));
    }

    #[test]
    fn encapsulated_html_is_taken_from_the_html_tags() {
        let rtf = br"{\rtf1\ansi\fromhtml1 {\*\htmltag64}\htmlrtf {\b\htmlrtf0 {\*\htmltag <b>}Bold{\*\htmltag </b>}\htmlrtf }\htmlrtf0}";
        assert_eq!(rtf_body(rtf), (true, "<b>Bold</b>".to_owned()));
    }
}
