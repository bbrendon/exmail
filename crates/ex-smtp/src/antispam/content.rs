//! Content Filter: the SCL framework of `Microsoft.Exchange.Transport.Agent.ContentFilter.ContentFilterAgent`
//! without SmartScreen. Exchange scores the text of a message with the proprietary SmartScreen engine and its
//! data files; none of that is available, so the only content signal is the custom word list
//! (`Add-ContentFilterPhrase`), which SmartScreen applies as: a good word gives SCL 0, a bad word SCL 9, both
//! together SCL 0 (calibrated against Exchange SE on the lab). Everything else about the agent (bypass lists,
//! per-recipient safe lists, thresholds, delete / reject / quarantine, the headers) follows the original.

use crate::mime;
use base64::Engine;
use ex_core::config::{ContentFilter, ContentFilterPhrase, PhraseInfluence};

/// The words of a text: runs of letters and digits, lower-cased.
fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

fn contains_phrase(text: &[String], phrase: &[String]) -> bool {
    !phrase.is_empty() && text.windows(phrase.len()).any(|w| w == phrase)
}

/// What the custom word list says about a text.
#[derive(Debug, PartialEq, Eq)]
pub enum WordVerdict {
    /// No phrase of the list occurs.
    None,
    /// A `GoodWord` occurs: SCL 0.
    Good,
    /// A `BadWord` occurs and no `GoodWord`: SCL 9.
    Bad,
}

pub fn custom_words(phrases: &[ContentFilterPhrase], text: &str) -> WordVerdict {
    if phrases.is_empty() {
        return WordVerdict::None;
    }
    let words = tokens(text);
    let (mut good, mut bad) = (false, false);
    for p in phrases {
        if contains_phrase(&words, &tokens(&p.phrase)) {
            match p.influence {
                PhraseInfluence::GoodWord => good = true,
                PhraseInfluence::BadWord => bad = true,
            }
        }
    }
    match (good, bad) {
        (true, _) => WordVerdict::Good,
        (false, true) => WordVerdict::Bad,
        _ => WordVerdict::None,
    }
}

/// Subject and readable body text of a message (quoted-printable and base64 decoded, HTML tags dropped).
pub fn text_of(raw: &[u8]) -> String {
    let mut out = String::new();
    if let Some(s) = mime::header_value(raw, "subject") {
        out.push_str(&decode_words(&s));
        out.push('\n');
    }
    let (end, _) = mime::header_block(raw);
    collect(&raw[..end.min(raw.len())], &raw[end.min(raw.len())..], 0, &mut out);
    out
}

fn collect(head: &[u8], body: &[u8], depth: usize, out: &mut String) {
    let ctype = mime::header_value(head, "content-type").unwrap_or_else(|| "text/plain".into());
    let lower = ctype.to_ascii_lowercase();
    if lower.starts_with("multipart/") && depth < 6 {
        let Some(b) = param(&ctype, "boundary") else { return };
        let delim = format!("--{b}");
        let text = String::from_utf8_lossy(body);
        for part in text.split(&delim).skip(1) {
            if part.starts_with("--") {
                break;
            }
            let part = part.trim_start_matches(['\r', '\n']).as_bytes();
            let (e, _) = mime::header_block(part);
            let e = e.min(part.len());
            collect(&part[..e], &part[e..], depth + 1, out);
        }
        return;
    }
    if lower.starts_with("message/rfc822") || !(lower.starts_with("text/")) {
        return;
    }
    let cte = mime::header_value(head, "content-transfer-encoding").unwrap_or_default().trim().to_ascii_lowercase();
    let decoded: Vec<u8> = match cte.as_str() {
        "base64" => base64::engine::general_purpose::STANDARD.decode(body.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect::<Vec<_>>()).unwrap_or_default(),
        "quoted-printable" => qp_decode(body),
        _ => body.to_vec(),
    };
    let text = String::from_utf8_lossy(&decoded);
    if lower.starts_with("text/html") {
        let mut in_tag = false;
        for c in text.chars() {
            match c {
                '<' => in_tag = true,
                '>' => {
                    in_tag = false;
                    out.push(' ');
                }
                c if !in_tag => out.push(c),
                _ => {}
            }
        }
    } else {
        out.push_str(&text);
    }
    out.push('\n');
}

fn param(value: &str, name: &str) -> Option<String> {
    let l = value.to_ascii_lowercase();
    let i = l.find(&format!("{name}="))? + name.len() + 1;
    let rest = &value[i..];
    Some(match rest.strip_prefix('"') {
        Some(q) => q.split('"').next()?.to_owned(),
        None => rest.split([';', ' ', '\t', '\r', '\n']).next()?.to_owned(),
    })
}

fn qp_decode(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'=' {
            if b.get(i + 1) == Some(&b'\r') || b.get(i + 1) == Some(&b'\n') {
                i += if b.get(i + 1) == Some(&b'\r') && b.get(i + 2) == Some(&b'\n') { 3 } else { 2 };
                continue;
            }
            if let Some(h) = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(h);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// RFC 2047 encoded words in a header value.
fn decode_words(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("=?") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 2..];
        let parts: Vec<&str> = tail.splitn(4, '?').collect();
        if let [_charset, enc, text, after] = parts[..] && let Some(after) = after.strip_prefix('=') {
            let bytes = match enc.to_ascii_uppercase().as_str() {
                "B" => base64::engine::general_purpose::STANDARD.decode(text).ok(),
                "Q" => Some(qp_decode(text.replace('_', " ").as_bytes())),
                _ => None,
            };
            if let Some(b) = bytes {
                out.push_str(&String::from_utf8_lossy(&b));
                rest = after;
                continue;
            }
        }
        out.push_str("=?");
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// `BypassedSenders`: an address, or the sender's domain (`contoso.com`, or `*.contoso.com` with subdomains).
pub fn sender_bypassed(cfg: &ContentFilter, sender: &str) -> bool {
    if sender.is_empty() {
        return false;
    }
    let domain = sender.rsplit_once('@').map_or("", |(_, d)| d).to_ascii_lowercase();
    cfg.bypassed_senders.iter().any(|a| a.eq_ignore_ascii_case(sender))
        || cfg.bypassed_sender_domains.iter().any(|d| {
            let d = d.to_ascii_lowercase();
            match d.strip_prefix("*.") {
                Some(rest) => domain == rest || domain.ends_with(&format!(".{rest}")),
                None => domain == d,
            }
        })
}

/// What happens to one recipient at a given SCL (`GetAction`), thresholds as the config has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Bypass,
    Delete,
    Reject,
    Quarantine,
}

pub fn action(cfg: &ContentFilter, scl: i32, quarantine_mailbox_valid: bool) -> Action {
    let delete = if cfg.scl_delete_enabled { cfg.scl_delete_threshold } else { i32::MAX };
    let reject = if cfg.scl_reject_enabled { cfg.scl_reject_threshold } else { i32::MAX };
    let quarantine = if cfg.scl_quarantine_enabled { cfg.scl_quarantine_threshold } else { i32::MAX };
    if scl >= delete {
        Action::Delete
    } else if scl >= reject {
        Action::Reject
    } else if scl >= quarantine && quarantine_mailbox_valid {
        Action::Quarantine
    } else {
        Action::Bypass
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(phrase: &str, i: PhraseInfluence) -> ContentFilterPhrase {
        ContentFilterPhrase { phrase: phrase.into(), influence: i }
    }
    use PhraseInfluence::{BadWord, GoodWord};

    #[test]
    fn custom_words_match_whole_words_like_exchange() {
        let l = [p("zorkblatt", BadWord), p("snorkelgood", GoodWord), p("red pill", BadWord)];
        // Calibrated against the lab (Exchange SE SmartScreen custom word list).
        assert_eq!(custom_words(&l, "This has ZORKBLATT here"), WordVerdict::Bad, "case-insensitive");
        assert_eq!(custom_words(&l, "azorkblattsb inside"), WordVerdict::None, "not inside a word");
        assert_eq!(custom_words(&l, "zorkblatt and snorkelgood"), WordVerdict::Good, "a good word wins");
        assert_eq!(custom_words(&l, "take the red  pill now"), WordVerdict::Bad, "white space is flexible");
        assert_eq!(custom_words(&l, "take the pill red"), WordVerdict::None);
        assert_eq!(custom_words(&l, "(zorkblatt!)"), WordVerdict::Bad, "punctuation separates words");
        assert_eq!(custom_words(&[], "zorkblatt"), WordVerdict::None);
    }

    #[test]
    fn text_extraction_decodes_parts() {
        let raw = concat!(
            "Subject: =?utf-8?B?em9ya2JsYXR0?= sale\r\nContent-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n",
            "--b1\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nhello =7Ezork=\r\nblatt\r\n",
            "--b1\r\nContent-Type: text/html\r\nContent-Transfer-Encoding: base64\r\n\r\nPGI+cmVkPC9iPiBwaWxs\r\n--b1--\r\n"
        );
        let t = text_of(raw.as_bytes());
        assert!(t.contains("zorkblatt sale"), "{t:?}");
        assert!(t.contains("~zorkblatt"), "{t:?}");
        assert!(tokens(&t).windows(2).any(|w| w == ["red", "pill"]), "html tags are dropped: {t:?}");
        assert_eq!(custom_words(&[p("zorkblatt", BadWord)], &t), WordVerdict::Bad);
        assert!(!text_of(b"Content-Type: image/png\r\n\r\nzorkblatt").contains("zork"), "binary parts are not read");
    }

    #[test]
    fn bypassed_senders_and_domains() {
        let c = ContentFilter {
            bypassed_senders: vec!["Boss@Corp.example".into()],
            bypassed_sender_domains: vec!["partner.example".into(), "*.wild.example".into()],
            ..ContentFilter::default()
        };
        assert!(sender_bypassed(&c, "boss@corp.example"));
        assert!(sender_bypassed(&c, "x@PARTNER.example"));
        assert!(!sender_bypassed(&c, "x@sub.partner.example"), "a plain domain is exact");
        assert!(sender_bypassed(&c, "x@wild.example") && sender_bypassed(&c, "x@a.b.wild.example"));
        assert!(!sender_bypassed(&c, "x@notwild.example"));
        assert!(!sender_bypassed(&c, ""));
    }

    #[test]
    fn thresholds_and_actions_with_the_original_defaults() {
        let mut c = ContentFilter::default();
        // Defaults: reject at 7 (enabled), delete at 9 and quarantine at 9 (both disabled).
        assert_eq!(action(&c, 6, true), Action::Bypass);
        assert_eq!(action(&c, 7, true), Action::Reject);
        assert_eq!(action(&c, 9, true), Action::Reject);
        assert_eq!(action(&c, -1, true), Action::Bypass);
        c.scl_delete_enabled = true;
        assert_eq!(action(&c, 8, true), Action::Reject);
        assert_eq!(action(&c, 9, true), Action::Delete, "delete outranks reject");
        c.scl_reject_enabled = false;
        assert_eq!(action(&c, 8, true), Action::Bypass);
        c.scl_quarantine_enabled = true;
        c.scl_quarantine_threshold = 5;
        assert_eq!(action(&c, 5, true), Action::Quarantine);
        assert_eq!(action(&c, 5, false), Action::Bypass, "no valid quarantine mailbox: accepted");
        assert_eq!(action(&c, 9, true), Action::Delete);
    }
}
