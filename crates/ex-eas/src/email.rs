//! Email items <-> EAS `ApplicationData`, body selection/truncation and attachments.

use crate::email_date;
use ex_store::followup::{FollowUp, FollowUpInfo};
use ex_store::{Flags, Item};
use ex_wbxml::{
    Element,
    tags::{airsync, airsyncbase as ab, email as em, email2 as em2, tasks},
};
use mail_parser::{AddressList, MessageParser};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// One `BodyPreference` entry.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BodyPref {
    /// 1 plain text, 2 HTML, 3 RTF, 4 MIME.
    pub typ: u8,
    pub truncation: Option<usize>,
    pub all_or_none: bool,
    /// Preview length in characters (16.x).
    pub preview: Option<usize>,
}

/// One `BodyPartPreference` entry (protocol 14.x/16.x).
///
/// Exchange's `BodyPartPreference.Type` accepts only HTML: the setter throws
/// `StatusCode.BodyPartPreferenceTypeNotSupported` (164) for any other type the parser maps (1, 3, 4); 0 and 5 are
/// not body types and `ParsePreference` returns no preference for them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BodyPartPref {
    /// Absent `TruncationSize` is Exchange's default of -1 (the whole part).
    pub truncation: Option<usize>,
    pub all_or_none: bool,
    pub preview: Option<usize>,
}

/// Per-collection `Options`, persisted so a request without `Options` reuses them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Options {
    pub filter_type: i64,
    pub prefs: Vec<BodyPref>,
    pub mime_support: i64,
    pub truncation: Option<usize>,
    /// `BodyPartPreference` entries (14.x/16.x); only the first is used.
    #[serde(default)]
    pub body_parts: Vec<BodyPartPref>,
    /// Set by the parser when a `BodyPartPreference` makes Exchange fail the request: 164 for a type other than HTML,
    /// 4 for the same type twice. Never persisted.
    #[serde(skip)]
    pub body_part_error: Option<i64>,
    /// Set for ItemOperations Fetch, which gives the MIME body no `MIMETruncation`.
    #[serde(skip)]
    pub fetch: bool,
}

impl Options {
    pub fn parse(el: &Element) -> Options {
        let mut o = Options {
            filter_type: el.int_of(airsync::FILTER_TYPE).unwrap_or(0),
            mime_support: el.int_of(airsync::MIME_SUPPORT).unwrap_or(0),
            truncation: el.int_of(airsync::TRUNCATION).and_then(|v| usize::try_from(v).ok()),
            fetch: false,
            prefs: Vec::new(),
            body_parts: Vec::new(),
            body_part_error: None,
        };
        for p in el.find_all(ab::BODY_PREFERENCE) {
            let typ = p.int_of(ab::TYPE).unwrap_or(0);
            if !(1..=4).contains(&typ) {
                continue;
            }
            o.prefs.push(BodyPref {
                typ: typ as u8,
                truncation: p.int_of(ab::TRUNCATION_SIZE).and_then(|v| usize::try_from(v).ok()),
                all_or_none: p.int_of(ab::ALL_OR_NONE).unwrap_or(0) == 1,
                preview: p.int_of(ab::PREVIEW).and_then(|v| usize::try_from(v).ok()).map(|v| v.min(255)),
            });
        }
        // A type it maps to a BodyType other
        // than HTML is refused by the BodyPartPreference setter (164); the same type twice is a protocol error (4).
        let mut seen = [false; 256];
        for p in el.find_all(ab::BODY_PART_PREFERENCE) {
            let Some(typ) = p.int_of(ab::TYPE) else { continue };
            let Some(slot) = usize::try_from(typ).ok().filter(|t| *t < seen.len()) else { continue };
            if seen[slot] {
                o.body_part_error = Some(4);
                break;
            }
            seen[slot] = true;
            match typ {
                2 => o.body_parts.push(BodyPartPref {
                    truncation: p.int_of(ab::TRUNCATION_SIZE).and_then(|v| usize::try_from(v).ok()),
                    all_or_none: p.int_of(ab::ALL_OR_NONE).unwrap_or(0) == 1,
                    preview: p.int_of(ab::PREVIEW).and_then(|v| usize::try_from(v).ok()),
                }),
                // 1 (plain), 3 (RTF) and 4 (MIME) reach the BodyPartPreference.Type setter, which allows HTML only.
                1 | 3 | 4 => {
                    o.body_part_error = Some(164);
                    break;
                }
                // 0 and 5 are not body types: ParsePreference returns no preference for them.
                _ => {}
            }
        }
        o
    }
}

fn quote_name(name: &str) -> String {
    format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The display name of a recipient: the name in the header, else the mailbox display name of a local address.
///
fn recipient_name<'a>(m: &mail_parser::Mailbox<'a>, names: &'a HashMap<String, String>) -> Option<&'a str> {
    m.name()
        .filter(|n| !n.trim().is_empty() && Some(*n) != m.address())
        .or_else(|| m.address().and_then(|a| names.get(&a.to_ascii_lowercase()).map(String::as_str)))
        .or_else(|| m.address())
}

/// `"Name" <addr>, ...` as Exchange renders recipient headers in `Email:To` etc.
pub fn format_addresses(list: Option<AddressList<'_>>, names: &HashMap<String, String>) -> Option<String> {
    let parts: Vec<String> = list?.mailboxes().filter_map(|m| format_mailbox(&m, names)).collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// `Email:From`: an item has one sender, the first address of the From header.
// The item's PidTagSentRepresenting* participant; lab (2026-12-24): `From: a, b` syncs as `a`.
pub fn format_from(list: Option<AddressList<'_>>, names: &HashMap<String, String>) -> Option<String> {
    list?.mailboxes().find_map(|m| format_mailbox(&m, names))
}

fn format_mailbox(m: &mail_parser::Mailbox<'_>, names: &HashMap<String, String>) -> Option<String> {
    let addr = m.address()?;
    Some(match recipient_name(m, names).filter(|n| *n != addr) {
        Some(n) => format!("{} <{addr}>", quote_name(n)),
        None => addr.to_owned(),
    })
}

pub fn display_names(list: Option<AddressList<'_>>, names: &HashMap<String, String>) -> Option<String> {
    let list = list?;
    let parts: Vec<String> = list.mailboxes().filter_map(|m| recipient_name(&m, names).map(str::to_owned)).collect();
    (!parts.is_empty()).then(|| parts.join(";"))
}

/// Directory display names of every address a message names, for [`format_addresses`] and [`display_names`].
pub async fn directory_names(ctx: &crate::Ctx, raw: &[u8]) -> HashMap<String, String> {
    let Some(msg) = MessageParser::new().parse(raw) else { return HashMap::new() };
    let mut addresses: Vec<String> = Vec::new();
    for list in [msg.to(), msg.cc(), msg.from(), msg.reply_to()] {
        let Some(list) = list else { continue };
        for m in list.mailboxes() {
            if let Some(a) = m.address() {
                let a = a.to_owned();
                if !addresses.iter().any(|x| x.eq_ignore_ascii_case(&a)) {
                    addresses.push(a);
                }
            }
        }
    }
    ctx.store().display_names(&addresses).await.unwrap_or_default()
}

fn thread_topic(subject: &str) -> String {
    ex_store::conversation::topic(subject)
}

pub fn importance(msg: &mail_parser::Message<'_>) -> i64 {
    let h = msg.headers();
    if let Some(v) = h.get("importance").and_then(|h| h.value().as_text().map(str::to_ascii_lowercase)) {
        match v.trim() {
            "high" => return 2,
            "low" => return 0,
            _ => {}
        }
    }
    if let Some(v) = h.get("x-priority").and_then(|h| h.value().as_text().map(str::to_owned)) {
        match v.trim().chars().next() {
            Some('1' | '2') => return 2,
            Some('4' | '5') => return 0,
            _ => {}
        }
    }
    1
}

/// Does the message carry a real `text/html` part (not just HTML converted from text)?
pub fn has_html_part(msg: &mail_parser::Message<'_>) -> bool {
    msg.parts().any(|p| p.is_content_type("text", "html"))
}

fn truncate_str(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub fn is_signed_or_encrypted(raw: &[u8]) -> bool {
    let head = &raw[..raw.len().min(4096)];
    let lower = String::from_utf8_lossy(head).to_ascii_lowercase();
    lower.contains("multipart/signed") || lower.contains("pkcs7-mime") || lower.contains("pkcs7-signature")
}

/// Whether the request asks for the MIME body: a `BodyPreference` of type 4 and a `MIMESupport` that allows it.
pub fn wants_mime(opts: &Options, raw: &[u8]) -> bool {
    let asks = opts.mime_support == 2 || (opts.mime_support == 1 && is_signed_or_encrypted(raw));
    asks && opts.prefs.iter().any(|p| p.typ == 4)
}

/// Builds the `AirSyncBase:Body` element for a message according to the client's body preferences.
// BodyConversionUtilities.ConvertToPlainTextStream / ConvertHtmlStream (sizes). MIME only when MIMESupport asks for
// it; otherwise the first of the native type, the lower-fidelity types and the higher ones (text <-> HTML) that the
// preferences list is served, in that order and not in the order of the preferences. A message none of them fits
// (and a request without any BodyPreference) is announced with its native type and size, Truncated 1 and no data.
pub fn body_element(msg: &mail_parser::Message<'_>, raw: &[u8], opts: &Options, mime: Option<&[u8]>) -> Element {
    let prefs = &opts.prefs;
    let has_html = has_html_part(msg);
    let native: u8 = if has_html { 2 } else { 1 };
    // An HTML message's text body is what the HtmlToText converter makes of the HTML.
    let raw_html = if has_html { msg.body_html(0).map(|c| c.into_owned()).unwrap_or_default() } else { String::new() };
    let plain = if has_html { crate::htmlconv::html_to_text(&raw_html) } else { msg.body_text(0).map(|c| c.into_owned()).unwrap_or_default() };
    let html = || if has_html { html_body(msg) } else { crate::htmlconv::text_to_html(&plain) };
    // Body.Size, which ConvertToPlainTextStream reports for a cut text, is the stored size itself (UTF-16 bytes for text).
    let (native_size, stored_size) = if has_html {
        (raw_html.len(), raw_html.len())
    } else {
        let units = plain.encode_utf16().count();
        (units, units * 2)
    };

    let asks_mime = opts.mime_support == 2 || (opts.mime_support == 1 && is_signed_or_encrypted(raw));
    let mut body = Element::new(ab::BODY);
    // (type, data, estimated size, truncated, the preference served)
    let mut served: Option<(u8, Option<String>, usize, bool, BodyPref)> = None;
    if let Some(p) = prefs.iter().find(|p| p.typ == 4).filter(|_| asks_mime) {
        served = Some((4, None, mime.unwrap_or(raw).len(), false, p.clone()));
    } else {
        // GetData(type, truncation): the data and the size the property reports.
        let get = |t: u8, trunc: Option<usize>| -> (String, usize) {
            if t == 3 {
                // A truncation of 0 is
                // the stored size and no data; otherwise the first `trunc` bytes of the compressed RTF are base64 encoded and
                // the size is the length of that stream, or the stored body size once the stream is as long as the limit.
                if trunc == Some(0) {
                    return (String::new(), native_size);
                }
                let rtf = crate::rtf::compress(&if has_html { crate::rtf::html_to_rtf(&raw_html, if internet_cpid(msg) == 20127 { "us-ascii" } else { "utf-8" }) } else { crate::rtf::text_to_rtf(&plain) });
                let cut = &rtf[..trunc.map_or(rtf.len(), |l| l.min(rtf.len()))];
                let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, cut);
                let total = if trunc.is_none_or(|l| data.len() < l) {
                    data.len()
                } else if stored_size == 0 {
                    // An empty text body reports the whole compressed stream (lab).
                    rtf.len()
                } else {
                    stored_size
                };
                return (data, total);
            }
            let text = if t == 2 { html() } else { plain.clone() };
            let data = trunc.map_or(text.as_str(), |l| truncate_str(&text, l)).to_owned();
            let num = data.len();
            let total = if t == 1 {
                // ConvertToPlainTextStream: the stored size once the text was cut.
                if trunc.is_none_or(|l| num < l) { num } else { stored_size }
            } else if trunc.is_some() && native_size > num {
                // ConvertHtmlStream: the original size when the HTML was cut short of it.
                native_size
            } else {
                num
            };
            (data, total)
        };
        // The native type, the lower ones, then the higher.
        for t in if native == 1 { [1u8, 2, 3] } else { [2, 1, 3] } {
            let Some(p) = prefs.iter().find(|p| p.typ == t) else { continue };
            match p.truncation {
                // ClientAccepts: AllOrNone with a size takes the whole body or nothing.
                Some(l) if p.all_or_none => {
                    let (data, total) = get(t, None);
                    if data.len() >= l && total > l {
                        continue;
                    }
                    let n = data.len();
                    served = Some((t, Some(data), n, false, p.clone()));
                }
                trunc => {
                    let (data, total) = get(t, trunc);
                    let cut = trunc.is_some_and(|l| total > l && data.len() >= l);
                    served = Some((t, Some(data), total, cut, p.clone()));
                }
            }
            break;
        }
    }
    let Some((typ, text, estimated, truncated, pref)) = served else {
        body.push(Element::text(ab::TYPE, native));
        body.push(Element::text(ab::ESTIMATED_DATA_SIZE, native_size));
        body.push(Element::text(ab::TRUNCATED, 1));
        return body;
    };
    body.push(Element::text(ab::TYPE, typ));
    body.push(Element::text(ab::ESTIMATED_DATA_SIZE, estimated));
    if typ == 4 {
        let data = mime.unwrap_or(raw);
        let limit = if opts.fetch { None } else { pref.truncation };
        let cut = limit.is_some_and(|l| l < data.len());
        if cut {
            body.push(Element::text(ab::TRUNCATED, 1));
        }
        let n = if cut { limit.unwrap_or(0) } else { data.len() };
        if n > 0 {
            body.push(Element::inline_bytes(ab::DATA, data[..n].to_vec()));
        }
        return body;
    }
    if truncated {
        body.push(Element::text(ab::TRUNCATED, 1));
    }
    let empty = text.as_deref().is_none_or(str::is_empty);
    if let Some(text) = text.filter(|t| !t.is_empty()) {
        body.push(Element::text(ab::DATA, text));
    }
    // A plain text body carries no preview unless it was cut to nothing.
    if let Some(n) = pref.preview.filter(|n| *n > 0 && (typ != 1 || empty)) {
        let preview: String = plain.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(n).collect();
        body.push(Element::text(ab::PREVIEW, preview));
    }
    body
}

fn html_body(msg: &mail_parser::Message<'_>) -> String {
    crate::htmlconv::html_to_html(&msg.body_html(0).map(|c| c.into_owned()).unwrap_or_default())
}

/// The `AirSyncBase:BodyPart` element (protocol 14.x/16.x) for the first `BodyPartPreference`.
///
/// Exchange serves the item's *unique part*: the part of the conversation body this message contributes, written as an
/// HTML fragment by `ItemPart.WriteUniquePart` -> `FragmentInfo.WriteHtml` -> `ConversationBodyScanner.WriteLines` ->
/// `HtmlWriter`. A message that starts the conversation has no quoted text, so its unique part is its whole body. For a
/// text body the HTML writer wraps the lines in the editor's defaults; an HTML body keeps its blocks and `<p>`
/// paragraphs become the editor's spaced blocks.
pub fn body_part_element(msg: &mail_parser::Message<'_>, opts: &Options) -> Option<Element> {
    let pref = opts.body_parts.first()?;
    let full = unique_body_html(msg);
    let trunc = pref.truncation;
    let (data, total, truncated) = if let (true, Some(limit)) = (pref.all_or_none, trunc) {
        // AllOrNone: the whole part or, when it is larger than the limit, nothing.
        if full.len() >= limit && full.len() > limit {
            (None, full.len(), true)
        } else {
            (Some(full.clone()), full.len(), false)
        }
    } else {
        let d = trunc.map_or_else(|| full.clone(), |limit| truncate_str(&full, limit).to_owned());
        let total = match trunc {
            Some(limit) if full.len() >= limit => full.len(),
            _ => d.len(),
        };
        let cut = trunc.is_some_and(|limit| d.len() >= limit && total > limit);
        (Some(d), total, cut)
    };
    let mut bp = Element::new(ab::BODY_PART);
    bp.push(Element::text(ab::STATUS, 1));
    bp.push(Element::text(ab::TYPE, 2));
    bp.push(Element::text(ab::ESTIMATED_DATA_SIZE, total));
    if truncated {
        bp.push(Element::text(ab::TRUNCATED, 1));
    }
    if let Some(d) = data.filter(|d| !d.is_empty()) {
        bp.push(Element::text(ab::DATA, &d));
    }
    if let Some(n) = pref.preview.filter(|n| *n > 0) {
        let preview: String = unique_body_text(msg).chars().take(n).collect();
        let preview = preview.trim_end();
        if !preview.is_empty() {
            bp.push(Element::text(ab::PREVIEW, preview));
        }
    }
    Some(bp)
}

/// The unique part as HTML: the text body in the editor's defaults, or the HTML body's blocks.
fn unique_body_html(msg: &mail_parser::Message<'_>) -> String {
    if has_html_part(msg) {
        unique_html(&msg.body_html(0).map(|c| c.into_owned()).unwrap_or_default())
    } else {
        let text = msg.body_text(0).map(|c| c.into_owned()).unwrap_or_default();
        let esc = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let inner = esc.replace("\r\n", "\n").replace('\n', "<br>\r\n\r\n");
        format!("<div>\r\n<div><font size=\"2\"><span style=\"font-size:10pt;\">{inner}</span></font></div>\r\n</div>\r\n")
    }
}

/// The unique part's text: the body text itself, or the HTML body's plain-text rendering.
fn unique_body_text(msg: &mail_parser::Message<'_>) -> String {
    if has_html_part(msg) {
        crate::htmlconv::html_to_text(&msg.body_html(0).map(|c| c.into_owned()).unwrap_or_default())
    } else {
        msg.body_text(0).map(|c| c.into_owned()).unwrap_or_default()
    }
}

/// An HTML body's unique part: its blocks without the document wrapper, in the form `HtmlWriter` gives them.
///
/// The normalising `html_to_html` converter supplies the body's block structure (`HtmlWriter` line rules); the
/// conversation body writer's paragraph treatment turns `<p>` into the editor's spaced block and expands `<br>`, and
/// does not keep a table's implied `<tbody>`.
fn unique_html(html: &str) -> String {
    let full = crate::htmlconv::html_to_html(html);
    let lower = full.to_ascii_lowercase();
    let (from, to) = match lower.find("<body").and_then(|i| lower[i..].find('>').map(|j| i + j + 1)) {
        Some(from) => (from, lower.rfind("</body>").filter(|t| *t >= from).unwrap_or(full.len())),
        None => (0, full.len()),
    };
    let inner = full[from..to].strip_prefix("\r\n").unwrap_or(&full[from..to]).to_owned();
    let inner = inner.replace("<tbody>\r\n", "").replace("</tbody>\r\n", "");
    let inner = paragraphs_to_blocks(&inner);
    // HtmlWriter starts a new line after every <br>; the scanner's line writer adds the blank line it writes before
    // text that follows a break.
    let inner = inner.replace("<br>\r\n", "<br>\r\n\r\n");
    let inner = margin_block(&inner, "ul");
    let inner = margin_block(&inner, "ol");
    format!("<div>\r\n<div>\r\n{inner}</div>\r\n</div>\r\n")
}

/// `<p ...>...</p>` as the editor's spaced blocks (`<div style="margin-top:14pt;margin-bottom:14pt;">`), keeping the
/// paragraph's other attributes and its own style declarations.
fn paragraphs_to_blocks(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 64);
    let mut rest = s;
    while let Some(i) = rest.find("<p") {
        let boundary = rest.as_bytes().get(i + 2).is_none_or(|c| matches!(c, b'>' | b' ' | b'\t' | b'\r' | b'\n'));
        if !boundary {
            out.push_str(&rest[..i + 2]);
            rest = &rest[i + 2..];
            continue;
        }
        out.push_str(&rest[..i]);
        let Some(off) = rest[i..].find('>') else { break };
        let end = i + off;
        out.push_str(&spaced_block(&rest[i + 2..end]));
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out.replace("</p>", "</div>")
}

fn spaced_block(attrs: &str) -> String {
    let (style, others) = take_style(attrs);
    let mut out = String::from("<div");
    let others = others.trim();
    if !others.is_empty() {
        out.push(' ');
        out.push_str(others);
    }
    out.push_str(" style=\"margin-top:14pt;margin-bottom:14pt;");
    if let Some(style) = style.filter(|s| !s.trim().is_empty()) {
        out.push_str(style.trim());
        if !style.trim_end().ends_with(';') {
            out.push(';');
        }
    }
    out.push_str("\">");
    out
}

/// Splits a `style` attribute out of a tag's attribute text: (its value, the other attributes).
fn take_style(attrs: &str) -> (Option<String>, String) {
    let lower = attrs.to_ascii_lowercase();
    let Some(pos) = lower.find("style") else { return (None, attrs.to_owned()) };
    let before = &attrs[..pos];
    if !before.is_empty() && !before.ends_with(char::is_whitespace) {
        return (None, attrs.to_owned());
    }
    let rest_start = pos + "style".len();
    let after = attrs[rest_start..].trim_start();
    let Some(after) = after.strip_prefix('=') else { return (None, attrs.to_owned()) };
    let after = after.trim_start();
    let (value, end) = if let Some(q) = after.strip_prefix('"') {
        match q.find('"') {
            Some(i) => (q[..i].to_owned(), rest_start + (attrs[rest_start..].len() - after.len()) + 1 + i + 1),
            None => (q.to_owned(), attrs.len()),
        }
    } else if let Some(q) = after.strip_prefix('\'') {
        match q.find('\'') {
            Some(i) => (q[..i].to_owned(), rest_start + (attrs[rest_start..].len() - after.len()) + 1 + i + 1),
            None => (q.to_owned(), attrs.len()),
        }
    } else {
        let n = after.find(char::is_whitespace).unwrap_or(after.len());
        (after[..n].to_owned(), rest_start + (attrs[rest_start..].len() - after.len()) + n)
    };
    let mut others = String::with_capacity(attrs.len());
    others.push_str(before);
    others.push_str(&attrs[end..]);
    (Some(value), others)
}

/// Gives a plain `<ul>`/`<ol>` the editor's paragraph spacing (the conversation writer's list blocks carry it).
fn margin_block(s: &str, tag: &str) -> String {
    s.replace(&format!("<{tag}>"), &format!("<{tag} style=\"margin-top:14pt;margin-bottom:14pt;\">"))
}

/// `Email:InternetCPID`, the item's `PidTagInternetCodepage` (`BodySchema.InternetCpid`). Exchange stores an item whose
/// bodies are pure ASCII in us-ascii (`ItemCharsetDetector.SetItemCharset`, lab: 20127); everything else keeps the
/// body's charset (exmail stores bodies as UTF-8). The same derivation is used for the property in `ex-mapi`.
fn internet_cpid(msg: &mail_parser::Message<'_>) -> i64 {
    let ascii = |b: Option<std::borrow::Cow<'_, str>>| b.is_none_or(|t| t.is_ascii());
    if ascii(msg.body_text(0)) && ascii(msg.body_html(0)) { 20127 } else { 65001 }
}

/// Short reference for attachment `idx` of a message: `<collection>:<n>:<idx>`, URL-encoded as Exchange sends it
/// (the lab answers `8%3a1%3a0`).
pub fn file_reference(short: &str, n: i64, idx: usize) -> String {
    format!("{short}%3a{n}%3a{idx}")
}

fn attachments_element(msg: &mail_parser::Message<'_>, short: &str, n: i64) -> Option<Element> {
    let mut list = Element::new(ab::ATTACHMENTS);
    let hidden = ex_assist::meeting::hidden_calendar_parts(&part_kinds(msg));
    for (idx, part) in msg.attachments().enumerate().filter(|(i, _)| !hidden[*i]) {
        let name = part.attachment_name().map(str::to_owned).unwrap_or_else(|| format!("attachment{}", idx + 1));
        let method = if part.is_message() { 5 } else { 1 };
        let mut a = Element::new(ab::ATTACHMENT)
            .with(Element::text(ab::DISPLAY_NAME, name))
            .with(Element::text(ab::FILE_REFERENCE, file_reference(short, n, idx)))
            .with(Element::text(ab::METHOD, method))
            .with(Element::text(ab::ESTIMATED_DATA_SIZE, part.decoded_len()));
        if let Some(cid) = part.content_id() {
            a.push(Element::text(ab::CONTENT_ID, cid.trim_matches(['<', '>'])));
            a.push(Element::text(ab::IS_INLINE, i32::from(part.is_inline())));
        }
        list.push(a);
    }
    (!list.children.is_empty()).then_some(list)
}

/// (type, subtype, has a `method` parameter) of every attachment; the iTIP calendar part of a meeting message is
/// not an attachment (Exchange converts it into the message).
fn part_kinds(msg: &mail_parser::Message<'_>) -> Vec<(String, String, bool)> {
    msg.attachments()
        .map(|p| {
            let ct = p.content_type();
            (ct.map(|c| c.ctype().to_ascii_lowercase()).unwrap_or_default(), ct.and_then(|c| c.subtype()).map(str::to_ascii_lowercase).unwrap_or_default(), ct.and_then(|c| c.attribute("method")).is_some())
        })
        .collect()
}

/// Extracts attachment `idx`: (file name, content type, bytes).
pub fn attachment_bytes(raw: &[u8], idx: usize) -> Option<(String, String, Vec<u8>)> {
    let msg = MessageParser::new().parse(raw)?;
    let part = msg.attachments().nth(idx)?;
    let name = part.attachment_name().map(str::to_owned).unwrap_or_else(|| format!("attachment{}", idx + 1));
    let ct = part
        .content_type()
        .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")))
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    let data = if part.is_message() { part.raw_body().to_vec() } else { part.decoded().into_owned() };
    Some((name, ct, data))
}

/// The `Email:Flag` element of an item. Exchange writes the flag data in the order of `FlagData.SubProperties`:
/// type, status, then the flag's subject or its reminder state (`XsoFlagProperty.LoadFlagData`). An item flagged
/// through EWS carries the subject the flag was set with; a flag set by an ActiveSync client without one carries
/// `ReminderSet` 0 (`XsoFlagProperty.SetFlag` sets the reminder to not set).
fn flag_element(item: &Item, always: bool, info: Option<&FollowUpInfo>) -> Option<Element> {
    let complete = item.flags.contains(Flags::FLAG_COMPLETE) && !item.flags.contains(Flags::FLAGGED);
    if !item.flags.contains(Flags::FLAGGED) && !complete {
        return always.then(|| Element::new(em::FLAG));
    }
    let mut f = Element::new(em::FLAG);
    // Lab (reatest1, 2026-12-14): a flag set with FlagStatus Flagged reads "Flag for follow up" (`PidLidFlagRequest`); a message
    // completed without a flag request reads "Follow up" (the request the item holds, else the status's default).
    let request = info.and_then(|i| i.request.as_deref()).unwrap_or(if complete { "Follow up" } else { "Flag for follow up" });
    f.push(Element::text(em::FLAG_TYPE, request));
    f.push(Element::text(em::STATUS, if complete { 1 } else { 2 }));
    if complete {
        // CompleteTime is `FlagCompleteTime`, DateCompleted (a Tasks element) `CompleteDate`; the lab writes DateCompleted first.
        if let Some(t) = info.and_then(|i| i.complete_date) {
            f.push(Element::text(tasks::DATE_COMPLETED, email_date(t)));
        }
        if let Some(t) = info.and_then(|i| i.complete_time) {
            f.push(Element::text(em::COMPLETE_TIME, email_date(t)));
        }
    } else if let Some((s, d)) = info.and_then(|i| i.start.zip(i.due)) {
        // The dates are all or nothing (`XsoFlagProperty.SetFlag`); the local ones are UTC here.
        f.push(Element::text(tasks::START_DATE, email_date(s)));
        f.push(Element::text(tasks::UTC_START_DATE, email_date(s)));
        f.push(Element::text(tasks::DUE_DATE, email_date(d)));
        f.push(Element::text(tasks::UTC_DUE_DATE, email_date(d)));
    }
    // AirSyncFlagProperty: a task-quality property is written on the Tasks page.
    if let Some(subject) = item.props.get("flagSubject").and_then(|v| v.as_str()) {
        f.push(Element::text(tasks::SUBJECT, subject));
    } else if let Some(set) = item.props.get("flagReminderSet").and_then(|v| v.as_bool()) {
        f.push(Element::text(tasks::REMINDER_SET, i32::from(set)));
    }
    Some(f)
}

/// What the item's flag holds beyond its status (the dates), read for a flagged or completed item only.
pub async fn flag_of(ctx: &crate::Ctx, item: &Item) -> Option<FollowUpInfo> {
    if item.flags.follow_up_status() == 0 {
        return None;
    }
    Some(ctx.store().follow_up_info(ctx.aid(), item).await)
}

/// Flag markers kept in `Item::props` (see [`flag_element`]): the subject EWS stored with the flag, and whether an
/// ActiveSync client created the flag (which makes Exchange report `ReminderSet`).
pub fn flag_props(item: &Item, flagged: bool) -> serde_json::Value {
    let mut p = item.props.clone();
    if let Some(o) = p.as_object_mut() {
        o.remove("flagSubject");
        o.remove("flagReminderSet");
        if flagged {
            o.insert("flagReminderSet".to_owned(), serde_json::Value::Bool(false));
        }
    }
    p
}

/// The conversation an item belongs to (`Email2:ConversationId`): the id the store stamped at delivery
/// (`PidTagConversationId`). Rows written before the column existed fall back to hashing their subject, which is the
/// same value.
pub fn conversation_id(item: &Item) -> [u8; 16] {
    item.conv_id
        .as_deref()
        .and_then(|b| <[u8; 16]>::try_from(b).ok())
        .unwrap_or_else(|| ex_store::conversation::id(&item.subject))
}

/// `Email2:ConversationIndex`: the components of the item's conversation index, never the 22-byte MAPI form.
/// The index the store stamped at delivery comes from
/// the message's `Thread-Index` header (InboundMimeHeadersParser) or, when there was none, from
/// `ConversationIndex.CreateNew` (header = FILETIME bits 63..24). Rows written before the column existed use the
/// header directly, exactly as this function used to.
pub fn conversation_index(item: &Item, thread_index: Option<&str>) -> Vec<u8> {
    if let Some(index) = &item.conv_index {
        return ex_store::conversation::components(index).unwrap_or_default();
    }
    legacy_conversation_index(thread_index, item.received_at)
}

/// The components of a `Thread-Index` header, or a new five-byte header for a message without a valid one.
fn legacy_conversation_index(thread_index: Option<&str>, received: chrono::DateTime<chrono::Utc>) -> Vec<u8> {
    use base64::Engine;
    let valid = thread_index
        .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v.split_whitespace().collect::<String>()).ok())
        .filter(|b| b.len() >= 22 && (b.len() - 22) % 5 == 0);
    if let Some(b) = valid {
        let mut out = b[1..6].to_vec();
        out.extend_from_slice(&b[22..]);
        return out;
    }
    // FILETIME: 100 ns intervals since 1601-01-01 (ConversationIndex.WriteHeader).
    let ft = received.timestamp().saturating_add(11_644_473_600).saturating_mul(10_000_000)
        + i64::from(received.timestamp_subsec_nanos() / 100);
    (0..5).map(|i| ((ft >> (56 - 8 * i)) & 0xFF) as u8).collect()
}

/// `ApplicationData` for an email. `full` is false only for a read-flag-only change, which Exchange sends as just
/// `Read` (`SyncCollection.ConvertServerToClientObject`, `ChangeType.ReadFlagChange`).
#[cfg(test)]
pub fn app_data(item: &Item, raw: &[u8], opts: &Options, short: &str, n: i64, version: u16, full: bool) -> Element {
    app_data_with_verb(item, raw, opts, short, n, version, full, None, None, &HashMap::new(), None)
}

/// The recorded `LastVerbExecuted` of an email for protocol versions that carry it (14.0 and later).
pub async fn last_verb_of(ctx: &crate::Ctx, item: &Item) -> Option<(i32, Option<chrono::DateTime<chrono::Utc>>)> {
    if ctx.version < 140 {
        return None;
    }
    ctx.store().last_verb(ctx.aid(), item.id).await.ok().flatten()
}

/// `Email2:LastVerbExecuted` (1 reply, 2 reply all, 3 forward, otherwise 0) and `LastVerbExecutionTime`.
fn push_last_verb(ad: &mut Element, verb: Option<(i32, Option<chrono::DateTime<chrono::Utc>>)>) {
    let Some((v, at)) = verb else { return };
    ad.push(Element::text(
        em2::LAST_VERB_EXECUTED,
        match v {
            102 => 1,
            103 => 2,
            104 => 3,
            _ => 0,
        },
    ));
    if let Some(at) = at {
        ad.push(Element::text(em2::LAST_VERB_EXECUTION_TIME, email_date(at)));
    }
}

/// [`app_data`] with the item's recorded last verb (see [`last_verb_of`]).
#[allow(clippy::too_many_arguments)]
pub fn app_data_with_verb(
    item: &Item,
    raw: &[u8],
    opts: &Options,
    short: &str,
    n: i64,
    version: u16,
    full: bool,
    verb: Option<(i32, Option<chrono::DateTime<chrono::Utc>>)>,
    flag: Option<FollowUpInfo>,
    names: &HashMap<String, String>,
    owner: Option<&str>,
) -> Element {
    let mut ad = Element::new(airsync::APPLICATION_DATA);
    if !full {
        ad.push(Element::text(em::READ, i32::from(item.flags.contains(Flags::SEEN))));
        ad.push(flag_element(item, true, flag.as_ref()).unwrap_or_else(|| Element::new(em::FLAG)));
        push_last_verb(&mut ad, verb);
        return ad;
    }
    let parser = MessageParser::new();
    let Some(msg) = parser.parse(raw) else {
        // Unparsable message: expose the stored summary only.
        ad.push(Element::text(em::SUBJECT, &item.subject));
        ad.push(Element::text(em::DATE_RECEIVED, email_date(item.received_at)));
        ad.push(Element::text(em::READ, i32::from(item.flags.contains(Flags::SEEN))));
        ad.push(Element::text(em::MESSAGE_CLASS, "IPM.Note"));
        return ad;
    };
    let subject = msg.subject().unwrap_or_default().to_owned();
    if let Some(v) = format_addresses(msg.to(), names) {
        ad.push(Element::text(em::TO, v));
    }
    if let Some(v) = format_addresses(msg.cc(), names) {
        ad.push(Element::text(em::CC, v));
    }
    if let Some(v) = format_from(msg.from(), names) {
        ad.push(Element::text(em::FROM, v));
    }
    if let Some(v) = format_addresses(msg.reply_to(), names) {
        ad.push(Element::text(em::REPLY_TO, v));
    }
    ad.push(Element::text(em::SUBJECT, &subject));
    ad.push(Element::text(em::DATE_RECEIVED, email_date(item.received_at)));
    if let Some(v) = display_names(msg.to(), names) {
        ad.push(Element::text(em::DISPLAY_TO, v));
    }
    ad.push(Element::text(em::THREAD_TOPIC, thread_topic(&subject)));
    ad.push(Element::text(em::IMPORTANCE, importance(&msg)));
    ad.push(Element::text(em::READ, i32::from(item.flags.contains(Flags::SEEN))));
    // Exchange (lab recording): the attachment list comes before the body.
    if let Some(atts) = attachments_element(&msg, short, n) {
        ad.push(atts);
    }
    // Before 12.1 the body is Email:Body (Truncation option, whole body by default), not a BodyPreference one.
    let legacy;
    let opts = if version < 121 && opts.prefs.is_empty() {
        legacy = Options { prefs: vec![BodyPref { typ: 1, truncation: opts.truncation, ..BodyPref::default() }], ..opts.clone() };
        &legacy
    } else {
        opts
    };
    // BodyPartPreference and no BodyPreference.
    let skip_body = version >= 140 && !opts.body_parts.is_empty() && opts.prefs.is_empty();
    if !skip_body {
        let mime = wants_mime(opts, raw).then(|| crate::mime::render(item, &msg, names, owner));
        ad.push(body_element(&msg, raw, opts, mime.as_deref()));
    }
    let meeting_el = crate::meeting::meeting_request_element(item, raw, version, |name, addr| {
        if name.trim().is_empty() || name == addr { addr.to_owned() } else { format!("{} <{addr}>", quote_name(name)) }
    });
    // The item's own class (IPM.Schedule.Meeting.* for meeting messages) with its content class.
    ad.push(Element::text(em::MESSAGE_CLASS, if item.item_class.is_empty() { "IPM.Note" } else { item.item_class.as_str() }));
    let is_meeting = meeting_el.is_some();
    if let Some(m) = meeting_el {
        ad.push(m);
    }
    ad.push(Element::text(em::INTERNET_CPID, internet_cpid(&msg)));
    // Exchange (lab recording): an Add lists Flag (empty when the message is not flagged) between InternetCPID and
    // ContentClass, and Categories (empty when there are none) after the conversation properties.
    ad.push(flag_element(item, true, flag.as_ref()).unwrap_or_else(|| Element::new(em::FLAG)));
    ad.push(Element::text(em::CONTENT_CLASS, if is_meeting { "urn:content-classes:calendarmessage" } else { "urn:content-classes:message" }));
    ad.push(Element::text(ab::NATIVE_BODY_TYPE, if has_html_part(&msg) { 2 } else { 1 }));
    if version >= 140 {
        let id = conversation_id(item);
        ad.push(Element::opaque(em2::CONVERSATION_ID, id.to_vec()));
        ad.push(Element::opaque(
            em2::CONVERSATION_INDEX,
            conversation_index(item, msg.headers().get("Thread-Index").and_then(|h| std::str::from_utf8(h.raw_value()).ok())),
        ));
        push_last_verb(&mut ad, verb);
    }
    if version >= 140 {
        let mut cats = Element::new(em::CATEGORIES);
        for k in item.keywords.iter().filter(|k| !k.starts_with('$') && !k.starts_with('\\')) {
            cats.push(Element::text(em::CATEGORY, k));
        }
        ad.push(cats);
        if !opts.body_parts.is_empty()
            && let Some(bp) = body_part_element(&msg, opts)
        {
            ad.push(bp);
        }
    }
    if version >= 160 {
        ad.push(Element::text(em2::IS_DRAFT, i32::from(item.flags.contains(Flags::DRAFT))));
    }
    ad
}

/// The per-item status of a client `Change` whose ApplicationData Exchange's Email schema cannot convert.
///
/// Reads, flags and categories are the properties a client may set; anything else is a read-only schema property and
/// `AirSyncSetToDefaultStrategy` / the property converters throw `ConversionException`, answered as item status 6.
/// A flag with status 2 needs a type, one with status 1 (complete) needs a completion time.
pub fn change_error(data: &Element, version: u16, draft: bool) -> Option<i64> {
    for child in &data.children {
        if child.tag == em::READ || child.tag == em::CATEGORIES {
            continue;
        }
        if child.tag == em::SUBJECT && version >= 160 && draft {
            continue;
        }
        if child.tag != em::FLAG {
            return Some(6);
        }
        match child.int_of(em::STATUS) {
            None | Some(0) => {}
            Some(2) if child.text_of(em::FLAG_TYPE).is_none() => return Some(6),
            Some(1) if child.text_of(em::COMPLETE_TIME).is_none() => return Some(6),
            Some(1 | 2) => {}
            Some(_) => return Some(6),
        }
    }
    None
}

/// Result of a client `Change` on an email: the new flags, the categories (if sent) and the new property blob when the
/// `Flag` element changed the flag markers of [`flag_element`].
pub fn apply_change(item: &Item, data: &Element) -> (Flags, Option<Vec<String>>, Option<serde_json::Value>, Option<FollowUp>) {
    let mut flags = item.flags;
    if let Some(r) = data.int_of(em::READ) {
        flags = if r != 0 { flags.with(Flags::SEEN) } else { flags.without(Flags::SEEN) };
    }
    let mut props = None;
    let mut follow = None;
    if let Some(f) = data.find(em::FLAG) {
        // Status 2 `SetFlag`, 1 `CompleteFlag`, else `ClearFlag`.
        let status = f.int_of(em::STATUS).unwrap_or(0);
        let date = |tag| f.text_of(tag).and_then(|t| chrono::DateTime::parse_from_rfc3339(t.trim()).ok()).map(|d| d.with_timezone(&chrono::Utc));
        match status {
            2 => {
                flags = flags.with_follow_up(2);
                follow = Some(FollowUp::Flagged { start: date(tasks::UTC_START_DATE), due: date(tasks::UTC_DUE_DATE) });
            }
            1 => {
                flags = flags.with_follow_up(1);
                follow = Some(FollowUp::Complete { time: date(em::COMPLETE_TIME) });
            }
            _ => flags = flags.with_follow_up(0),
        }
        props = Some(flag_props(item, status == 2));
    }
    let cats = data.find(em::CATEGORIES).map(|c| {
        let mut keep: Vec<String> = item.keywords.iter().filter(|k| k.starts_with('$') || k.starts_with('\\')).cloned().collect();
        keep.extend(c.find_all(em::CATEGORY).filter_map(|e| e.as_str().map(str::to_owned)));
        keep
    });
    (flags, cats, props, follow)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(subject: &str) -> Item {
        Item {
            id: 1,
            account_id: 1,
            folder_id: 1,
            uid: 1,
            item_class: "IPM.Note".into(),
            subject: subject.into(),
            from_addr: String::new(),
            to_addrs: String::new(),
            message_id: None,
            sent_at: None,
            received_at: chrono::Utc::now(),
            size: 0,
            flags: Default::default(),
            keywords: vec![],
            blob: None,
            props: serde_json::json!({}),
            modseq: 1,
            created_modseq: 1,
            conv_id: None,
            conv_index: None,
        }
    }

    #[test]
    fn conversation_index_is_the_component_form() {
        use base64::Engine;
        // Exchange (lab capture 04-sync-changes): a reply's index is 10 bytes, a new conversation's 5.
        let mut idx = vec![1u8, 0xdd, 0x84, 0xd9, 0x6e, 0xb7];
        idx.extend_from_slice(&[0xaa; 16]);
        idx.extend_from_slice(&[0x4e, 0xf1, 0xfd, 0x50, 0x01]);
        let hdr = base64::engine::general_purpose::STANDARD.encode(&idx);
        let mut item = note("RE: Hello");
        item.conv_index = Some(idx);
        assert_eq!(conversation_index(&item, Some(&hdr)), [0xdd, 0x84, 0xd9, 0x6e, 0xb7, 0x4e, 0xf1, 0xfd, 0x50, 0x01]);
        // A row from before the column: not 22 + 5n bytes, so the store's own index, 5 bytes of FILETIME.
        let t = chrono::DateTime::parse_from_rfc3339("2026-12-05T21:16:31Z").unwrap().with_timezone(&chrono::Utc);
        let mut old = note("x");
        old.received_at = t;
        let own = conversation_index(&old, Some("AAAA"));
        assert_eq!(own.len(), 5);
        assert_eq!(own[0], 0x01);
        assert_eq!(conversation_index(&old, None), own);
        // A stamped index is used as it is, whatever the MIME says.
        let mut stamped = vec![1u8, 2, 3, 4, 5, 6];
        stamped.extend_from_slice(&[0u8; 16]);
        old.conv_index = Some(stamped);
        assert_eq!(conversation_index(&old, Some(&hdr)), [2, 3, 4, 5, 6]);
    }

    const MSG: &[u8] = b"From: \"Alice A\" <alice@example.com>\r\nTo: bob@example.com, Carol <carol@example.com>\r\nSubject: RE: Hello\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\nImportance: high\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nHello world, this is a long enough body\r\n--b\r\nContent-Type: application/pdf; name=\"a.pdf\"\r\nContent-Disposition: attachment; filename=\"a.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nSGVsbG8=\r\n--b--\r\n";

    #[test]
    fn body_truncation_and_types() {
        let msg = MessageParser::new().parse(MSG).unwrap();
        let o = Options { prefs: vec![BodyPref { typ: 1, truncation: Some(5), ..Default::default() }], ..Default::default() };
        let b = body_element(&msg, MSG, &o, None);
        assert_eq!(b.text_of(ab::DATA), Some("Hello"));
        assert_eq!(b.int_of(ab::TRUNCATED), Some(1));
        let o = Options { prefs: vec![BodyPref { typ: 2, ..Default::default() }], ..Default::default() };
        let b = body_element(&msg, MSG, &o, None);
        assert_eq!(b.int_of(ab::TYPE), Some(2));
        assert!(b.text_of(ab::DATA).unwrap().contains("<div class=\"PlainText\">Hello world"));
        // MIME is only served when the client asks for it with MIMESupport.
        let o = Options { prefs: vec![BodyPref { typ: 4, ..Default::default() }], ..Default::default() };
        // Without MIMESupport nothing the client lists fits: the native type, Truncated 1, no data (lab).
        let b = body_element(&msg, MSG, &o, None);
        assert_eq!((b.int_of(ab::TYPE), b.int_of(ab::TRUNCATED), b.find(ab::DATA).is_none()), (Some(1), Some(1), true));
        let html = b"From: a@example.com\r\nTo: b@example.com\r\nSubject: h\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>hi</p>";
        let hm = MessageParser::new().parse(&html[..]).unwrap();
        let b = body_element(&hm, html, &o, None);
        assert_eq!((b.int_of(ab::TYPE), b.int_of(ab::TRUNCATED), b.find(ab::DATA).is_none()), (Some(2), Some(1), true));
        // The native type wins over the order of the preferences.
        let both = Options { prefs: vec![BodyPref { typ: 2, ..Default::default() }, BodyPref { typ: 1, ..Default::default() }], ..Default::default() };
        assert_eq!(body_element(&msg, MSG, &both, None).int_of(ab::TYPE), Some(1));
        let h = body_element(&hm, html, &both, None);
        assert_eq!(h.int_of(ab::TYPE), Some(2));
        assert!(h.text_of(ab::DATA).unwrap().starts_with("<html>\r\n<head>\r\n<meta http-equiv"));
        let o = Options { mime_support: 2, ..o };
        let b = body_element(&msg, MSG, &o, None);
        assert_eq!(b.int_of(ab::TYPE), Some(4));
        assert_eq!(b.find(ab::DATA).unwrap().opaque.as_deref(), Some(MSG));
        assert!(b.find(ab::DATA).unwrap().inline, "MIME Data is an inline string, as Exchange sends it");
    }

    #[test]
    fn body_part_serves_the_unique_part_as_html_fragments() {
        // A text body: the editor's defaults around the lines, each newline as <br> and a blank line after it.
        let raw = b"From: a@b\r\nSubject: s\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nline one\r\nline two\r\n\r\npara two";
        let msg = MessageParser::new().parse(&raw[..]).unwrap();
        let o = Options { body_parts: vec![BodyPartPref::default()], ..Default::default() };
        let bp = body_part_element(&msg, &o).unwrap();
        assert_eq!(bp.int_of(ab::STATUS), Some(1));
        assert_eq!(bp.int_of(ab::TYPE), Some(2));
        assert_eq!(
            bp.text_of(ab::DATA),
            Some("<div>\r\n<div><font size=\"2\"><span style=\"font-size:10pt;\">line one<br>\r\n\r\nline two<br>\r\n\r\n<br>\r\n\r\npara two</span></font></div>\r\n</div>\r\n")
        );
        assert!(bp.find(ab::TRUNCATED).is_none());

        // An HTML body: the document's blocks, paragraphs as the editor's spaced blocks.
        let html = b"From: a@b\r\nSubject: s\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body><p>hello <b>bold</b> world</p></body></html>";
        let hm = MessageParser::new().parse(&html[..]).unwrap();
        let bp = body_part_element(&hm, &o).unwrap();
        assert_eq!(
            bp.text_of(ab::DATA),
            Some("<div>\r\n<div>\r\n<div style=\"margin-top:14pt;margin-bottom:14pt;\">hello <b>bold</b> world</div>\r\n</div>\r\n</div>\r\n")
        );

        // Lines broken with <br>, a list and a table: the editor's paragraph and list spacing, no implied <tbody>.
        let html = b"From: a@b\r\nSubject: s\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body><div>a</div><p>one</p><p>two <b>b</b></p><p>three<br>four</p><ul><li>x</li></ul><table><tr><td>c</td></tr></table></body></html>";
        let hm = MessageParser::new().parse(&html[..]).unwrap();
        let bp = body_part_element(&hm, &o).unwrap();
        assert_eq!(
            bp.text_of(ab::DATA),
            Some(
                "<div>\r\n<div>\r\n<div>a</div>\r\n<div style=\"margin-top:14pt;margin-bottom:14pt;\">one</div>\r\n\
                 <div style=\"margin-top:14pt;margin-bottom:14pt;\">two <b>b</b></div>\r\n\
                 <div style=\"margin-top:14pt;margin-bottom:14pt;\">three<br>\r\n\r\nfour</div>\r\n\
                 <ul style=\"margin-top:14pt;margin-bottom:14pt;\">\r\n<li>x</li></ul>\r\n\
                 <table>\r\n<tr>\r\n<td>c</td>\r\n</tr>\r\n</table>\r\n</div>\r\n</div>\r\n"
            )
        );
    }

    #[test]
    fn body_part_truncation_all_or_none_and_preview() {
        let raw = b"From: a@b\r\nSubject: s\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nline one\r\nline two";
        let msg = MessageParser::new().parse(&raw[..]).unwrap();
        // TruncationSize 10: the first ten bytes of the part; the estimate stays the full length.
        let o = Options { body_parts: vec![BodyPartPref { truncation: Some(10), ..Default::default() }], ..Default::default() };
        let bp = body_part_element(&msg, &o).unwrap();
        assert_eq!(bp.text_of(ab::DATA), Some("<div>\r\n<di"));
        assert_eq!(bp.int_of(ab::TRUNCATED), Some(1));
        assert!(bp.int_of(ab::ESTIMATED_DATA_SIZE).unwrap() > 10);
        // A truncation of 0 yields no data but is still reported truncated.
        let o = Options { body_parts: vec![BodyPartPref { truncation: Some(0), ..Default::default() }], ..Default::default() };
        let bp = body_part_element(&msg, &o).unwrap();
        assert!(bp.find(ab::DATA).is_none());
        assert_eq!(bp.int_of(ab::TRUNCATED), Some(1));
        // AllOrNone with a limit the part exceeds: no data, truncated, the full estimate.
        let o = Options {
            body_parts: vec![BodyPartPref { truncation: Some(10), all_or_none: true, ..Default::default() }],
            ..Default::default()
        };
        let bp = body_part_element(&msg, &o).unwrap();
        assert!(bp.find(ab::DATA).is_none());
        assert_eq!(bp.int_of(ab::TRUNCATED), Some(1));
        // Preview: the unique part's text, cut to the requested characters.
        let o = Options { body_parts: vec![BodyPartPref { preview: Some(5), ..Default::default() }], ..Default::default() };
        let bp = body_part_element(&msg, &o).unwrap();
        assert_eq!(bp.text_of(ab::PREVIEW), Some("line"));
    }

    #[test]
    fn body_part_preference_parsing() {
        let parse = |children: Vec<Element>| {
            let mut o = Element::new(airsync::OPTIONS);
            for c in children {
                o.push(c);
            }
            Options::parse(&o)
        };
        let pref = |typ: i64, extra: Vec<Element>| {
            let mut e = Element::new(ab::BODY_PART_PREFERENCE).with(Element::text(ab::TYPE, typ));
            for x in extra {
                e.push(x);
            }
            e
        };
        let o = parse(vec![pref(2, vec![Element::text(ab::TRUNCATION_SIZE, 40), Element::text(ab::ALL_OR_NONE, 1)])]);
        assert_eq!(o.body_part_error, None);
        assert_eq!(o.body_parts, vec![BodyPartPref { truncation: Some(40), all_or_none: true, preview: None }]);
        // Types 1, 3 and 4 reach the setter, which allows HTML only: the request fails with Status 164.
        for typ in [1, 3, 4] {
            assert_eq!(parse(vec![pref(typ, vec![])]).body_part_error, Some(164), "type {typ}");
        }
        // 0 and 5 are not body types and are ignored.
        assert!(parse(vec![pref(0, vec![]), pref(5, vec![])]).body_part_error.is_none());
        // The same type twice is a protocol error.
        assert_eq!(parse(vec![pref(2, vec![]), pref(2, vec![])]).body_part_error, Some(4));
    }

    #[test]
    fn body_part_preference_suppresses_the_body() {
        let item = note("Hello");
        let o = Options { body_parts: vec![BodyPartPref { truncation: Some(40), ..Default::default() }], ..Default::default() };
        let ad = app_data_with_verb(&item, MSG, &o, "1:1", 1, 141, true, None, None, &HashMap::new(), None);
        assert!(ad.find(ab::BODY).is_none(), "no Body when only BodyPartPreference is present");
        assert!(ad.find(ab::BODY_PART).is_some());
    }

    // An item whose bodies are pure ASCII is us-ascii
    // (20127, the lab's answer for the EWS-created fixtures); a body with other characters keeps its charset.
    #[test]
    fn internet_cpid_follows_the_body_charset() {
        let ascii = MessageParser::new().parse(MSG).unwrap();
        assert_eq!(internet_cpid(&ascii), 20127);
        let utf8: &[u8] = b"From: a@b\r\nSubject: s\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nGr\xc3\xbc\xc3\x9fe";
        assert_eq!(internet_cpid(&MessageParser::new().parse(utf8).unwrap()), 65001);
        let html: &[u8] = b"From: a@b\r\nSubject: s\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>\xc3\xa9</p>";
        assert_eq!(internet_cpid(&MessageParser::new().parse(html).unwrap()), 65001);
    }

    #[test]
    fn addresses_and_attachments() {
        let msg = MessageParser::new().parse(MSG).unwrap();
        let none = HashMap::new();
        assert_eq!(format_addresses(msg.from(), &none).unwrap(), "\"Alice A\" <alice@example.com>");
        assert_eq!(format_addresses(msg.to(), &none).unwrap(), "bob@example.com, \"Carol\" <carol@example.com>");
        // A local address without a header name takes the mailbox display name from the directory.
        let names = HashMap::from([("bob@example.com".to_owned(), "Bob B".to_owned())]);
        assert_eq!(format_addresses(msg.to(), &names).unwrap(), "\"Bob B\" <bob@example.com>, \"Carol\" <carol@example.com>");
        assert_eq!(display_names(msg.to(), &names).unwrap(), "Bob B;Carol");
        assert_eq!(thread_topic("RE: Fw: x"), "Fw: x");
        assert_eq!(importance(&msg), 2);
        let (name, ct, data) = attachment_bytes(MSG, 0).unwrap();
        assert_eq!((name.as_str(), ct.as_str(), data.as_slice()), ("a.pdf", "application/pdf", &b"Hello"[..]));
        assert!(attachments_element(&msg, "5", 1).is_some());
    }

    #[test]
    fn categories_start_with_14_0() {
        let item = note("RE: Hello");
        let o = Options::default();
        let old = app_data(&item, MSG, &o, "5", 1, 121, true);
        assert!(!old.has(em::CATEGORIES) && !old.has(em2::CONVERSATION_ID));
        assert!(app_data(&item, MSG, &o, "5", 1, 141, true).has(em::CATEGORIES));
    }
}
