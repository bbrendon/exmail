//! Signed and encrypted messages (S/MIME): a client sees one attachment `smime.p7m`, and writes one. For a clear-signed
//! message it holds the whole `multipart/signed` part, else the PKCS #7 blob. The signature covers exact bytes, so the
//! part goes between the attachment and the message unchanged.
//!

use base64::Engine;
use mail_parser::{Message, MessageParser};

use crate::mimeview::{Att, header_end};

const NAME: &str = "smime.p7m";

pub fn is_smime(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    ["smime", "smime.multipartsigned", "smime.encrypted", "smime.signedencrypted", "smime.signed"].iter().any(|s| c.strip_suffix(s).is_some_and(|h| h.ends_with('.')))
}

/// The class of an S/MIME message by its content; `None` for other messages.
pub fn class_of(raw: &[u8]) -> Option<String> {
    let low = type_field(raw)?.to_ascii_lowercase();
    // Cheap test first: every attached message a client opens comes here.
    if !low.contains("multipart/signed") && !low.contains("pkcs7-mime") {
        return None;
    }
    Some(ex_store::mime_class::message_class(raw, &MessageParser::default().parse(raw)?)).filter(|c| is_smime(c))
}

/// The attachment of a stored S/MIME message and, for a blob, the type the message declares; `None` when the content is
/// something else.
pub fn stored(raw: &[u8], msg: &Message<'_>) -> Option<(Att, String)> {
    let declared = type_field(raw).map(|f| unfold(f.split_once(':').map_or("", |(_, v)| v)))?;
    let low = declared.to_ascii_lowercase();
    let signed = low.starts_with("multipart/signed");
    if !signed && !low.starts_with("application/pkcs7-mime") && !low.starts_with("application/x-pkcs7-mime") {
        return None;
    }
    let mut a = Att { name: NAME.into(), ..Default::default() };
    if signed {
        a.content_type = "multipart/signed".into();
        a.data = type_field(raw)?.trim_end().as_bytes().to_vec();
        a.data.extend_from_slice(b"\r\n\r\n");
        a.data.extend_from_slice(parts(raw, &boundary(raw)?)?);
        return Some((a, String::new()));
    }
    a.content_type = low.split(';').next().unwrap_or_default().trim().to_owned();
    a.data = msg.root_part().decoded().into_owned();
    Some((a, declared))
}

/// A signed message as the message its signer wrote: the outer headers over the signed content. `None` when there is nothing
/// to open (encrypted, certificates only, damaged, not S/MIME). Nothing is verified, as in Exchange.
pub fn opened(raw: &[u8], class: &str) -> Option<Vec<u8>> {
    if !is_smime(class) {
        return None;
    }
    let msg = MessageParser::default().parse(raw)?;
    let (a, declared) = stored(raw, &msg)?;
    let inner = if a.content_type == "multipart/signed" {
        if !class.to_ascii_lowercase().ends_with(".multipartsigned") {
            return None;
        }
        first_part(raw, &boundary(raw)?)?.to_vec()
    } else {
        let kind = msg.content_type().and_then(|c| c.attribute("smime-type"))?;
        if declared.is_empty() || !["signed-data", "certs-only"].iter().any(|k| kind.eq_ignore_ascii_case(k)) {
            return None;
        }
        opaque_content(&a.data)?
    };
    let mut out = fields(raw, false);
    out.extend_from_slice(b"MIME-Version: 1.0\r\n");
    out.extend_from_slice(&fields(&inner, true));
    out.extend_from_slice(b"\r\n");
    let end = header_end(&inner);
    let body = &inner[end..];
    out.extend_from_slice(body.strip_prefix(b"\r\n\r\n").or_else(|| body.strip_prefix(b"\n\n")).or_else(|| body.strip_prefix(b"\r\n")).unwrap_or(body));
    Some(out)
}

/// The header fields that describe the content (`content`), or the others.
fn fields(raw: &[u8], content: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut keep = false;
    for line in raw[..header_end(raw)].split_inclusive(|b| *b == b'\n') {
        if !line.starts_with(b" ") && !line.starts_with(b"\t") {
            let l = line.to_ascii_lowercase();
            keep = !line.trim_ascii().is_empty() && if content { l.starts_with(b"content-") } else { !l.starts_with(b"content-") && !l.starts_with(b"mime-version:") };
        }
        if keep {
            out.extend_from_slice(line.trim_ascii_end());
            out.extend_from_slice(b"\r\n");
        }
    }
    out
}

/// A boundary line: nothing but the end mark and blanks after the boundary (another boundary may begin with this one).
fn is_mark(line: &[u8], mark: &str) -> bool {
    line.strip_prefix(mark.as_bytes()).is_some_and(|r| r.strip_prefix(b"--").unwrap_or(r).trim_ascii().is_empty())
}

/// The first part of a multipart body, with its headers.
fn first_part<'a>(raw: &'a [u8], boundary: &str) -> Option<&'a [u8]> {
    let body = parts(raw, boundary)?;
    let start = body.iter().position(|b| *b == b'\n')? + 1;
    let mark = format!("--{boundary}");
    let mut at = start;
    for line in body[start..].split_inclusive(|b| *b == b'\n') {
        if is_mark(line, &mark) {
            let part = &body[start..at];
            return Some(part.strip_suffix(b"\r\n").or_else(|| part.strip_suffix(b"\n")).unwrap_or(part));
        }
        at += line.len();
    }
    None
}

/// Nesting a BER value may have here; real messages use under ten levels.
const MAX_DEPTH: usize = 24;

/// One BER value of any length form: (tag, contents, what follows).
fn ber(data: &[u8], depth: usize) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, &first) = (data.first()?, data.get(1)?);
    if tag & 0x1F == 0x1F || depth > MAX_DEPTH {
        return None;
    }
    if first == 0x80 {
        if tag & 0x20 == 0 {
            return None;
        }
        let body = &data[2..];
        let mut rest = body;
        while !rest.starts_with(&[0, 0]) {
            rest = ber(rest, depth + 1)?.2;
        }
        return Some((tag, &body[..body.len() - rest.len()], &rest[2..]));
    }
    let (len, at) = if first < 0x80 {
        (usize::from(first), 2)
    } else {
        let n = usize::from(first & 0x7F);
        if n > 4 {
            return None;
        }
        (data.get(2..2 + n)?.iter().fold(0usize, |v, b| v << 8 | usize::from(*b)), 2 + n)
    };
    let rest = &data[at..];
    Some((tag, rest.get(..len)?, &rest[len..]))
}

/// The bytes of an OCTET STRING, which may be made of pieces.
fn octets(tag: u8, body: &[u8], depth: usize, out: &mut Vec<u8>) -> Option<()> {
    match tag {
        0x04 => out.extend_from_slice(body),
        0x24 if depth <= MAX_DEPTH => {
            let mut rest = body;
            while !rest.is_empty() {
                let (t, b, r) = ber(rest, depth)?;
                octets(t, b, depth + 1, out)?;
                rest = r;
            }
        }
        _ => return None,
    }
    Some(())
}

/// The signed content inside a PKCS #7 SignedData blob.
fn opaque_content(blob: &[u8]) -> Option<Vec<u8>> {
    const SIGNED_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 1, 7, 2];
    const DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 1, 7, 1];
    fn take<'a>(data: &mut &'a [u8], tag: u8) -> Option<&'a [u8]> {
        let (t, body, rest) = ber(data, 0)?;
        *data = rest;
        (t == tag).then_some(body)
    }
    let mut at = blob;
    let mut info = take(&mut at, 0x30)?;
    if take(&mut info, 0x06)? != SIGNED_DATA {
        return None;
    }
    let mut wrapped = take(&mut info, 0xA0)?;
    let mut signed = take(&mut wrapped, 0x30)?;
    take(&mut signed, 0x02)?;
    take(&mut signed, 0x31)?;
    let mut content = take(&mut signed, 0x30)?;
    if take(&mut content, 0x06)? != DATA {
        return None;
    }
    let (tag, body, _) = ber(take(&mut content, 0xA0)?, 0)?;
    let mut out = Vec::new();
    octets(tag, body, 0, &mut out)?;
    (!out.is_empty()).then_some(out)
}

/// The content headers and the body of the message a client made: `declared` is the type it gave the message
/// (`Content-Type` in the Internet headers set). `None` when the attachment is not S/MIME content.
pub fn written(atts: &[Att], declared: &str) -> Option<Vec<u8>> {
    let [a] = atts else { return None };
    if a.is_message || a.data.is_empty() {
        return None;
    }
    // By the content too: an attachment stored before the message got its class has the type of its file name.
    let field = type_field(&a.data);
    if a.content_type.trim().to_ascii_lowercase().starts_with("multipart/") || field.is_some_and(|f| a.data.starts_with(f.as_bytes()) && f.to_ascii_lowercase().contains("multipart/signed")) {
        let field = field?;
        let msg = MessageParser::default().parse(&a.data)?;
        if !unfold(field.split_once(':')?.1).to_ascii_lowercase().starts_with("multipart/") || msg.root_part().children().len() != 2 {
            return None;
        }
        let mut out = field.trim_end().as_bytes().to_vec();
        out.extend_from_slice(b"\r\nMIME-Version: 1.0\r\n\r\n");
        out.extend_from_slice(parts(&a.data, &boundary(&a.data)?)?);
        return Some(out);
    }
    let header_safe = |s: &str| !s.is_empty() && s.bytes().all(|c| (0x20..0x7F).contains(&c));
    let name = if header_safe(&a.name) && !a.name.contains(['"', '\\']) { &a.name } else { NAME };
    let declared = unfold(declared);
    let kind = a.content_type.trim().to_ascii_lowercase();
    let kind = if kind.ends_with("pkcs7-mime") && header_safe(&kind) { kind } else { "application/pkcs7-mime".into() };
    let kind = if header_safe(&declared) && declared.to_ascii_lowercase().contains("pkcs7-mime") { if declared.len() > 60 { declared.replace("; ", ";\r\n\t") } else { declared } } else { format!("{kind}; name=\"{name}\"") };
    let mut out = format!("Content-Type: {kind}\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nMIME-Version: 1.0\r\n\r\n").into_bytes();
    for line in base64::engine::general_purpose::STANDARD.encode(&a.data).as_bytes().chunks(76) {
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
    }
    Some(out)
}

/// The first Content-Type field of the header block, as written (it may be folded).
fn type_field(raw: &[u8]) -> Option<&str> {
    let head = &raw[..header_end(raw)];
    let mut at = 0;
    let mut start = None;
    for line in head.split_inclusive(|b| *b == b'\n') {
        match start {
            Some(_) if line.starts_with(b" ") || line.starts_with(b"\t") => {}
            Some(s) => return std::str::from_utf8(&head[s..at]).ok(),
            None if line.get(..13).is_some_and(|n| n.eq_ignore_ascii_case(b"content-type:")) => start = Some(at),
            None => {}
        }
        at += line.len();
    }
    std::str::from_utf8(&head[start?..]).ok()
}

fn unfold(v: &str) -> String {
    v.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

fn boundary(raw: &[u8]) -> Option<String> {
    let msg = MessageParser::default().parse_headers(&raw[..raw.len().min(header_end(raw) + 4)])?;
    msg.content_type()?.attribute("boundary").map(str::to_owned).filter(|b| !b.is_empty())
}

/// The body from its first boundary on (Exchange drops the text before it).
fn parts<'a>(raw: &'a [u8], boundary: &str) -> Option<&'a [u8]> {
    let body = &raw[header_end(raw)..];
    let mark = format!("--{boundary}");
    let mut at = 0;
    for line in body.split_inclusive(|b| *b == b'\n') {
        if is_mark(line, &mark) {
            return Some(&body[at..]);
        }
        at += line.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert!(is_smime("IPM.Note.SMIME") && is_smime("ipm.note.smime.MultipartSigned") && is_smime("IPM.Note.SMIME.SignedEncrypted"));
        assert!(!is_smime("IPM.Note") && !is_smime("IPM.Note.SMIMEX") && !is_smime("SMIME"));
    }

    // openssl cms -sign -nodetach -noattr -nocerts, as a stream (indefinite lengths, a string in pieces: how Outlook writes) and DER.
    const BER: &str = "MIAGCSqGSIb3DQEHAqCAMIACAQExDTALBglghkgBZQMEAgEwgAYJKoZIhvcNAQcBoIAkgASB3kNvbnRlbnQtVHlwZTogbXVsdGlwYXJ0L21peGVkOyBib3VuZGFyeT0iaW4xIg0KDQotLWluMQ0KQ29udGVudC1UeXBlOiB0ZXh0L3BsYWluDQoNCm9wYXF1ZSB3b3Jkcw0KLS1pbjENCkNvbnRlbnQtVHlwZTogdGV4dC9wbGFpbjsgbmFtZT0iaW5uZXIudHh0Ig0KQ29udGVudC1EaXNwb3NpdGlvbjogYXR0YWNobWVudDsgZmlsZW5hbWU9ImlubmVyLnR4dCINCg0KaW5uZXINCi0taW4xLS0NCgAAAAAAADGBzDCByQIBATAlMA0xCzAJBgNVBAMMAlpaAhQyvmBTF2GXvYZFKw4LdquZgQmjzDALBglghkgBZQMEAgEwDQYJKoZIhvcNAQEBBQAEgYBTGFZC2tah91NXS0SM+Uo7RU84oldvFnRpWCsyehNUpPHkAKDLr6PG6xHbRQDDrz1rflDSy2cD/bfPXucCDzccuJ2opRuV5OtEs8TFnKwd5QdMJrGQtbUfDuw+DjS3BgTObFFZL5MqhJUPK9h4qfXXA7X7wG5IHtN+rWlgq2epoAAAAAAAAA==";
    const DER: &str = "MIIB5gYJKoZIhvcNAQcCoIIB1zCCAdMCAQExDTALBglghkgBZQMEAgEwge8GCSqGSIb3DQEHAaCB4QSB3kNvbnRlbnQtVHlwZTogbXVsdGlwYXJ0L21peGVkOyBib3VuZGFyeT0iaW4xIg0KDQotLWluMQ0KQ29udGVudC1UeXBlOiB0ZXh0L3BsYWluDQoNCm9wYXF1ZSB3b3Jkcw0KLS1pbjENCkNvbnRlbnQtVHlwZTogdGV4dC9wbGFpbjsgbmFtZT0iaW5uZXIudHh0Ig0KQ29udGVudC1EaXNwb3NpdGlvbjogYXR0YWNobWVudDsgZmlsZW5hbWU9ImlubmVyLnR4dCINCg0KaW5uZXINCi0taW4xLS0NCjGBzDCByQIBATAlMA0xCzAJBgNVBAMMAlpaAhQyvmBTF2GXvYZFKw4LdquZgQmjzDALBglghkgBZQMEAgEwDQYJKoZIhvcNAQEBBQAEgYBTGFZC2tah91NXS0SM+Uo7RU84oldvFnRpWCsyehNUpPHkAKDLr6PG6xHbRQDDrz1rflDSy2cD/bfPXucCDzccuJ2opRuV5OtEs8TFnKwd5QdMJrGQtbUfDuw+DjS3BgTObFFZL5MqhJUPK9h4qfXXA7X7wG5IHtN+rWlgq2epoA==";

    fn opaque(kind: &str, blob: &str) -> Vec<u8> {
        format!("From: a@b\r\nSubject: s\r\nMIME-Version: 1.0\r\nContent-Type: application/pkcs7-mime;\r\n\tsmime-type={kind}\r\nContent-Transfer-Encoding: base64\r\n\r\n{blob}\r\n").into_bytes()
    }

    #[test]
    fn signed_content_is_opened_with_the_outer_headers() {
        for blob in [BER, DER] {
            let s = String::from_utf8(opened(&opaque("signed-data", blob), "IPM.Note.SMIME").unwrap()).unwrap();
            assert!(s.starts_with("From: a@b\r\nSubject: s\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"in1\"\r\n\r\n--in1\r\n") && s.ends_with("\r\n--in1--\r\n"), "{s}");
            assert!(opened(&opaque("signed-data", blob), "IPM.Note").is_none());
            assert!(opened(&opaque("enveloped-data", blob), "IPM.Note.SMIME").is_none());
        }
        let clear = b"Subject: s\r\nContent-Type: multipart/signed; boundary=b\r\n\r\nx\r\n--b\r\nContent-Type: text/plain\r\nSubject: inner\r\n\r\nhi\r\n--b\r\n\r\nsig\r\n--b--\r\n";
        assert_eq!(opened(clear, "IPM.Note.SMIME.MultipartSigned").unwrap(), b"Subject: s\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nhi");
    }

    #[test]
    fn an_inner_boundary_may_begin_with_the_outer_one() {
        let raw = b"Content-Type: multipart/signed; boundary=b\r\n\r\n--b\r\nContent-Type: multipart/mixed; boundary=b1\r\n\r\n--b1\r\n\r\nhi\r\n--b1--\r\n--b \r\n\r\nsig\r\n--b--\r\n";
        assert!(opened(raw, "IPM.Note.SMIME.MultipartSigned").unwrap().ends_with(b"--b1\r\n\r\nhi\r\n--b1--"));
    }

    #[test]
    fn damaged_blobs_are_not_opened() {
        let good = base64::engine::general_purpose::STANDARD.decode(BER).unwrap();
        for n in 0..250 {
            assert!(opaque_content(&good[..n]).is_none(), "{n}");
        }
        for i in 0..good.len() {
            for v in [0, 0x24, 0x80, 0x84, 0xFF] {
                let mut b = good.clone();
                b[i] = v;
                let _ = opaque_content(&b);
            }
        }
        assert!(opaque_content(&[0x30, 0x80].repeat(1 << 20)).is_none());
        assert!(opaque_content(&[0x24, 0x80].repeat(1 << 20)).is_none());
    }

    #[test]
    fn hostile_content_is_refused_or_contained() {
        let att = |ct: &str, data: &[u8]| [Att { name: "a\"\r\nBcc: x@y".into(), content_type: ct.into(), data: data.to_vec(), ..Default::default() }];
        for data in [&b""[..], b"x", b"Content-Type: multipart/signed\r\n\r\n", b"Content-Type: multipart/signed; boundary=b\r\n\r\n--b\r\n\r\nonly one\r\n--b--", b"\xff\xfe", b"Content-Type: multipart/signed; boundary=\"\"\r\n\r\n--\r\n"] {
            assert!(written(&att("multipart/signed", data), "").is_none());
        }
        let out = String::from_utf8(written(&att("application/pkcs7-mime\r\nX: y", b"blob"), "application/pkcs7-mime; a=b\r\nBcc: z@y").unwrap()).unwrap();
        assert!(!out.contains("\nBcc") && !out.contains("\nX:"), "{out}");
    }
}
