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

/// Removes every header named `name` (with folded continuation lines).
pub fn remove_header(raw: &[u8], name: &str) -> Vec<u8> {
    let (end, _) = header_block(raw);
    let mut out = Vec::with_capacity(raw.len());
    let mut skipping = false;
    let prefix = format!("{}:", name.to_ascii_lowercase());
    for line in raw[..end].split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            if !skipping {
                out.extend_from_slice(line);
            }
            continue;
        }
        let lower: Vec<u8> = line.iter().take(prefix.len()).map(u8::to_ascii_lowercase).collect();
        skipping = lower == prefix.as_bytes();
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
