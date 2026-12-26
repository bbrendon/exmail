//! Minimal RFC 5322 header helpers (we never need a full parse in the SMTP layer).

/// Byte offset where the body starts (after the blank line), or `raw.len()` if there is no body.
/// The second value is the length of the header block itself (without the blank line).
pub fn header_block(raw: &[u8]) -> (usize, usize) {
    let mut i = 0;
    while i < raw.len() {
        // line start at i
        if raw[i] == b'\n' {
            return (i, i + 1);
        }
        if raw[i] == b'\r' && raw.get(i + 1) == Some(&b'\n') {
            return (i, i + 2);
        }
        match raw[i..].iter().position(|&b| b == b'\n') {
            Some(p) => i += p + 1,
            None => return (raw.len(), raw.len()),
        }
    }
    (raw.len(), raw.len())
}

/// Unfolded `(name, value)` pairs of the header block.
pub fn headers(raw: &[u8]) -> Vec<(String, String)> {
    let (end, _) = header_block(raw);
    let text = String::from_utf8_lossy(&raw[..end]);
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with([' ', '\t']) {
            if let Some(last) = out.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
        } else if let Some((n, v)) = line.split_once(':') {
            out.push((n.trim().to_owned(), v.trim().to_owned()));
        }
    }
    out
}

pub fn header_value(raw: &[u8], name: &str) -> Option<String> {
    headers(raw).into_iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

pub fn header_values(raw: &[u8], name: &str) -> Vec<String> {
    headers(raw).into_iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v).collect()
}

/// Headers the MIME library parses as address lists (`HeaderType.Address`).
const ADDRESS_HEADERS: &[&str] = &[
    "from", "sender", "to", "cc", "bcc", "reply-to", "resent-from", "resent-sender", "resent-to", "resent-cc", "resent-bcc", "resent-reply-to",
    "return-receipt-to", "disposition-notification-to", "x-ms-exchange-organization-bcc", "x-ms-exchange-crosspremises-bcc",
];

/// The other headers the MIME library knows of which a message keeps only the last: all but `Received`, `Comments`,
/// `Keywords`, `Resent-Date` and `Resent-Message-ID`. A header it does not know is left alone.
const SINGLE_HEADERS: &[&str] = &[
    "return-path", "date", "message-id", "subject", "summary", "x-priority", "precedence", "list-unsubscribe", "rr", "content-location",
    "content-language", "content-md5", "newsgroups", "importance", "content-class", "list-help", "adhoc", "content-base",
    "nntp-posting-host", "lines", "content-disposition", "bytes", "content-id", "followup-to", "reply-by", "x-msmail-priority",
    "deferred-delivery", "expires", "organization", "content-transfer-encoding", "encoding", "content-type", "apparently-to", "approved",
    "path", "references", "supersedes", "control", "in-reply-to", "list-subscribe", "content-description", "encrypted", "mime-version",
    "article", "distribution", "xref", "sensitivity", "expiry-date", "priority",
];

/// A message as a receive connector keeps it: the addresses of a repeated address header are appended to the first
/// one, and of another repeated header only the last stays. The top-level header block only.
// Lab (2026-12-24): two From headers are delivered as one
// `From: a, b`; of two Subject headers the second.
pub fn normalize_headers(raw: Vec<u8>) -> Vec<u8> {
    let (end, _) = header_block(&raw);
    // (lower-case name, the lines of the header)
    let mut fields: Vec<(String, Vec<u8>)> = Vec::new();
    for line in raw[..end].split_inclusive(|&b| b == b'\n') {
        if (line.starts_with(b" ") || line.starts_with(b"\t")) && let Some(f) = fields.last_mut() {
            f.1.extend_from_slice(line);
            continue;
        }
        let name = line.iter().position(|&b| b == b':').map(|c| String::from_utf8_lossy(&line[..c]).trim().to_ascii_lowercase()).unwrap_or_default();
        fields.push((name, line.to_vec()));
    }
    let mut at: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut gone = vec![false; fields.len()];
    let mut added: Vec<Vec<u8>> = vec![Vec::new(); fields.len()];
    let mut changed = false;
    for (i, (name, text)) in fields.iter().enumerate() {
        let address = ADDRESS_HEADERS.contains(&name.as_str());
        if !address && !SINGLE_HEADERS.contains(&name.as_str()) {
            continue;
        }
        let Some(&first) = at.get(name.as_str()) else {
            at.insert(name, i);
            continue;
        };
        changed = true;
        if address {
            gone[i] = true;
            let value = text.iter().position(|&b| b == b':').map_or(&[][..], |c| text[c + 1..].trim_ascii());
            if !value.is_empty() {
                added[first].extend_from_slice(b",\r\n ");
                added[first].extend_from_slice(value);
            }
        } else {
            gone[first] = true;
            at.insert(name, i);
        }
    }
    if !changed {
        return raw;
    }
    let mut out = Vec::with_capacity(raw.len());
    for (i, (_, text)) in fields.iter().enumerate() {
        if gone[i] {
            continue;
        }
        if added[i].is_empty() {
            out.extend_from_slice(text);
            continue;
        }
        let body = text.trim_ascii_end();
        out.extend_from_slice(body);
        // An empty first header takes the addresses without the comma.
        let skip = if body.ends_with(b":") { 1 } else { 0 };
        out.extend_from_slice(&added[i][skip..]);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(&raw[end..]);
    out
}

/// The headers a message received over SMTP is given when it has none: a `Message-ID` at this server's name (a blank
/// one is filled in where it stands), `From` the envelope sender and `To: Undisclosed recipients:;`. They are appended
/// to the header block; `Return-Path` and `Date` follow when the copy is stamped.
// Lab (2026-12-24): signed-in and anonymous submissions alike.
pub fn patch_received(raw: Vec<u8>, sender: &str, fqdn: &str) -> Vec<u8> {
    let (end, _) = header_block(&raw);
    let fqdn = if fqdn.is_empty() { "localhost" } else { fqdn };
    let id = || format!("<{}@{fqdn}>", uuid::Uuid::new_v4());
    let (mut head, mut has_id, mut has_from, mut has_to) = (Vec::with_capacity(end), false, false, false);
    // Set while the lines of a filled-in Message-ID's old, blank value go by.
    let mut replaced = false;
    for line in raw[..end].split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            if !replaced {
                head.extend_from_slice(line);
            }
            continue;
        }
        replaced = false;
        let name = line.iter().position(|&b| b == b':').map(|c| String::from_utf8_lossy(&line[..c]).trim().to_ascii_lowercase()).unwrap_or_default();
        match name.as_str() {
            "from" | "sender" | "resent-sender" | "resent-from" | "resent-reply-to" | "reply-to" | "return-receipt-to" | "errors-to" => has_from = true,
            "to" | "resent-to" | "cc" | "resent-cc" | "bcc" | "resent-bcc" | "apparently-to" => has_to = true,
            "message-id" => {
                has_id = true;
                if header_value(&raw, "message-id").is_none_or(|v| v.trim().is_empty()) {
                    head.extend_from_slice(format!("Message-ID: {}\r\n", id()).as_bytes());
                    replaced = true;
                    continue;
                }
            }
            _ => {}
        }
        head.extend_from_slice(line);
    }
    if !head.is_empty() && !head.ends_with(b"\n") {
        head.extend_from_slice(b"\r\n");
    }
    if !has_id {
        head.extend_from_slice(format!("Message-ID: {}\r\n", id()).as_bytes());
    }
    if !has_from && !sender.is_empty() {
        head.extend_from_slice(format!("From: <{sender}>\r\n").as_bytes());
    }
    if !has_to {
        head.extend_from_slice(b"To: Undisclosed recipients:;\r\n");
    }
    head.extend_from_slice(&raw[end..]);
    head
}

/// Whether the From header names several mailboxes while no Sender header says which of them sends: a mailbox does
/// not take such a message.
pub fn multiple_from_without_sender(raw: &[u8]) -> bool {
    let (end, start) = header_block(raw);
    let head = [&raw[..end.min(start)], b"\r\n"].concat();
    let Some(m) = mail_parser::MessageParser::new().parse_headers(&head) else { return false };
    // The mailboxes of a group count: the group is one item of the header.
    let several = m.from().is_some_and(|l| l.mailboxes().count() + l.iter().filter_map(|i| if let mail_parser::Address::Group(g) = i { Some(g.mailboxes().len()) } else { None }).sum::<usize>() > 1);
    several && header_value(raw, "sender").is_none_or(|v| addresses_in(&v).is_empty())
}

/// Removes every header named `name` (with folded continuation lines).
pub fn remove_header(raw: &[u8], name: &str) -> Vec<u8> {
    let (end, _) = header_block(raw);
    let mut out = Vec::with_capacity(raw.len());
    let mut skipping = false;
    for line in raw[..end].split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            if !skipping {
                out.extend_from_slice(line);
            }
            continue;
        }
        // The name as `headers` reads it: white space before the colon does not make it another header.
        skipping = line.iter().position(|&b| b == b':').is_some_and(|c| line[..c].trim_ascii().eq_ignore_ascii_case(name.as_bytes()));
        if !skipping {
            out.extend_from_slice(line);
        }
    }
    out.extend_from_slice(&raw[end..]);
    out
}

/// Extracts mailbox addresses from an address-list header value (`a@b, "N, N" <c@d>, grp: e@f;`).
pub fn addresses_in(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quote, mut angle, mut comment) = (false, false, 0u32);
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if let Some(a) = pick_address(cur) {
            out.push(a);
        }
        cur.clear();
    };
    let mut prev = ' ';
    for c in value.chars() {
        match c {
            '"' if prev != '\\' && comment == 0 => quote = !quote,
            '(' if !quote => comment += 1,
            ')' if !quote && comment > 0 => {
                comment -= 1;
                prev = c;
                continue;
            }
            '<' if !quote && comment == 0 => angle = true,
            '>' if !quote && comment == 0 => angle = false,
            ',' | ';' if !quote && !angle && comment == 0 => {
                flush(&mut cur, &mut out);
                prev = c;
                continue;
            }
            _ => {}
        }
        if comment == 0 {
            cur.push(c);
        }
        prev = c;
    }
    flush(&mut cur, &mut out);
    out
}

fn pick_address(s: &str) -> Option<String> {
    let s = s.trim();
    if let (Some(a), Some(b)) = (s.rfind('<'), s.rfind('>'))
        && a < b
    {
        let inner = s[a + 1..b].trim();
        return inner.contains('@').then(|| inner.to_owned());
    }
    // bare address, possibly after a group name "grp:"
    let s = s.rsplit(':').next().unwrap_or(s).trim();
    (s.contains('@') && !s.contains(char::is_whitespace)).then(|| s.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_lists() {
        assert_eq!(
            addresses_in("a@x.org, \"Doe, J\" <j@y.org>, grp: c@z.org;, Bob (b) <b@w.org>"),
            ["a@x.org", "j@y.org", "c@z.org", "b@w.org"]
        );
    }

    #[test]
    fn bcc_removed_with_folding() {
        let raw = b"From: a@b\r\nBcc: x@y,\r\n z@y\r\nTo: q@r\r\n\r\nBcc: body stays\r\n";
        let out = remove_header(raw, "bcc");
        assert_eq!(out, b"From: a@b\r\nTo: q@r\r\n\r\nBcc: body stays\r\n");
    }
}
