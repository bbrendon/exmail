//! The HTML of a message body, made safe for the page that shows it.
//!
//! Exchange runs `FilterHtmlContent` over the body before OWA gets it (the server-side `HtmlToHtml` converter of
//! `Microsoft.Exchange.Data.TextConverters` with `FilterHtml` on: scripts, event handlers, active content and form
//! controls are dropped; `BlockExternalImagesIfSenderUntrusted` removes images that would load from the network and
//! the item says so by `HasBlockedImages`; `AddBlankTargetToLinks` opens links in a new window). exmail applies that
//! to every HTML body of an OWA answer, whatever the request says (fail closed): a message must never run code in
//! the page of the mailbox owner.

use ammonia::Builder;
use serde_json::Value;
use std::collections::HashSet;

/// What the filter found in one body.
#[derive(Default, Debug, PartialEq)]
pub struct Outcome {
    pub blocked_images: bool,
}

fn builder(block_images: bool, blank_links: bool) -> Builder<'static> {
    let mut b = Builder::default();
    // Layout elements of mail; ammonia's default set (no script, style, form controls, frames, objects) plus these.
    b.add_tags(["font", "center", "u", "s", "strike", "big", "small", "tt", "article", "section", "header", "footer"]);
    b.add_generic_attributes(["style", "class", "dir", "lang", "align", "valign", "bgcolor", "color", "width", "height", "border", "cellpadding", "cellspacing"]);
    b.add_tag_attributes("font", ["face", "size", "color"]);
    b.add_tag_attributes("img", ["src", "alt", "width", "height"]);
    b.add_tag_attributes("a", ["target"]);
    b.link_rel(if blank_links { Some("noopener noreferrer") } else { None });
    // Only these schemes survive in links and images; `cid:` and `data:image` are the message's own parts.
    let schemes: HashSet<&str> = ["http", "https", "mailto", "tel", "cid", "data"].into_iter().collect();
    b.url_schemes(schemes);
    if blank_links {
        b.set_tag_attribute_value("a", "target", "_blank");
    }
    b.attribute_filter(move |element, attribute, value| {
        match (element, attribute) {
            ("a", "href") if value.trim_start().to_ascii_lowercase().starts_with("data:") => None,
            (_, "style") => safe_style(value).map(std::borrow::Cow::Owned),
            ("img", "src") if block_images && is_external(value) => None,
            ("img", "src") if value.to_ascii_lowercase().starts_with("data:") && !value.to_ascii_lowercase().starts_with("data:image/") => None,
            ("img", "src") if value.to_ascii_lowercase().starts_with("data:image/svg") => None,
            _ => Some(std::borrow::Cow::Borrowed(value)),
        }
    });
    b
}

fn is_external(url: &str) -> bool {
    let u = url.trim_start().to_ascii_lowercase();
    u.starts_with("http:") || u.starts_with("https:") || u.starts_with("//")
}

/// An inline style without the declarations that load or run (`url(`, `expression(`, `@import`, `javascript:`, `behavior`): the others stay
/// (lab 2026-12-22, `Set-MailboxMessageConfiguration -SignatureHtml`: `color:red;background:url(..);behavior:url(..)` is stored as `color:red`).
fn safe_style(v: &str) -> Option<String> {
    // A CSS escape (`\75rl(`) can spell anything: fail closed.
    if v.contains('\\') {
        return None;
    }
    const BAD: [&str; 8] = ["url(", "expression(", "@import", "javascript:", "behavior:", "-moz-binding", "vbscript:", "image-set("];
    let kept: Vec<&str> = v
        .split(';')
        .filter(|d| {
            let l: String = d.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
            !l.is_empty() && !BAD.iter().any(|b| l.contains(b))
        })
        .map(str::trim)
        .collect();
    if kept.is_empty() { None } else { Some(kept.join(";")) }
}

/// Filters one HTML document. `block_images`: external images are removed (and reported).
pub fn filter(html: &str, block_images: bool) -> (String, Outcome) {
    let blocked = block_images && has_external_image(html);
    (builder(block_images, true).clean(html).to_string(), Outcome { blocked_images: blocked })
}

/// The same filter for a stored HTML (a signature): the links keep their own attributes (`AddBlankTargetToLinks` is the reading pane's).
pub fn filter_stored(html: &str) -> String {
    builder(false, false).clean(html).to_string()
}

fn has_external_image(html: &str) -> bool {
    let l = html.to_ascii_lowercase();
    let mut rest = l.as_str();
    while let Some(i) = rest.find("<img") {
        rest = &rest[i + 4..];
        let tag = &rest[..rest.find('>').unwrap_or(rest.len())];
        if let Some(s) = tag.find("src") {
            let v = tag[s + 3..].trim_start().trim_start_matches('=').trim_start().trim_start_matches(['"', '\'']);
            if is_external(v) {
                return true;
            }
        }
    }
    false
}

/// Filters every body of an answer in place: an object with `"BodyType":"HTML"` and a `Value`, wherever it sits
/// (`Body`, `UniqueBody`, `NormalizedBody`). The item that holds it gets `HasBlockedImages` when images were removed.
/// `honor_block_status`: an item that carries `BlockStatus` false (a sender the user trusts, `Util.GetItemBlockStatus`) keeps
/// its external images.
pub fn filter_bodies(v: &mut Value, honor_block_status: bool) {
    match v {
        Value::Object(o) => {
            let mut blocked = false;
            let block = !honor_block_status || o.get("BlockStatus").and_then(Value::as_bool).unwrap_or(true);
            for key in ["Body", "UniqueBody", "NormalizedBody"] {
                if let Some(Value::Object(b)) = o.get_mut(key)
                    && b.get("BodyType").and_then(Value::as_str) == Some("HTML")
                    && let Some(Value::String(html)) = b.get_mut("Value")
                {
                    let (clean, out) = filter(html, block);
                    *html = clean;
                    blocked |= out.blocked_images;
                }
            }
            if blocked {
                o.insert("HasBlockedImages".into(), Value::Bool(true));
            }
            o.values_mut().for_each(|x| filter_bodies(x, honor_block_status));
        }
        Value::Array(a) => a.iter_mut().for_each(|x| filter_bodies(x, honor_block_status)),
        _ => {}
    }
}

/// Puts every HTML body of an answer into the scope element of the request's `CssScopeClassName`
/// A body that
/// came from plain text is the editor's `BodyFragment` / `PlainText` block, with runs of blanks as `&nbsp;`.
pub fn scope_bodies(v: &mut Value, scope: &str) {
    match v {
        Value::Object(o) => {
            for key in ["Body", "UniqueBody", "NormalizedBody"] {
                if let Some(Value::Object(b)) = o.get_mut(key)
                    && b.get("BodyType").and_then(Value::as_str) == Some("HTML")
                    && let Some(Value::String(html)) = b.get_mut("Value")
                {
                    *html = scoped(html, scope);
                }
            }
            o.values_mut().for_each(|x| scope_bodies(x, scope));
        }
        Value::Array(a) => a.iter_mut().for_each(|x| scope_bodies(x, scope)),
        _ => {}
    }
}

fn scoped(html: &str, scope: &str) -> String {
    let inner = match plain_text_of(html) {
        Some(text) => {
            let mut lines = String::new();
            let mut spaces = 0usize;
            let flush = |lines: &mut String, spaces: &mut usize| {
                if *spaces > 0 {
                    // A run of blanks keeps its width: all but the last are non-breaking.
                    lines.push_str(&"&nbsp;".repeat(*spaces - 1));
                    lines.push(' ');
                    *spaces = 0;
                }
            };
            for c in text.chars() {
                match c {
                    ' ' => spaces += 1,
                    '\r' => {}
                    '\n' => {
                        flush(&mut lines, &mut spaces);
                        lines.push_str("<br>\r\n");
                    }
                    _ => {
                        flush(&mut lines, &mut spaces);
                        match c {
                            '&' => lines.push_str("&amp;"),
                            '<' => lines.push_str("&lt;"),
                            '>' => lines.push_str("&gt;"),
                            _ => lines.push(c),
                        }
                    }
                }
            }
            flush(&mut lines, &mut spaces);
            // Lab: an empty body is one blank.
            if lines.is_empty() {
                lines.push_str("&nbsp;");
            }
            format!("<div class=\"BodyFragment\"><font size=\"2\"><span style=\"font-size:10pt;\">\r\n<div class=\"PlainText\">{lines}</div>\r\n</span></font></div>\r\n")
        }
        None => format!("<div>\r\n{}\r\n</div>\r\n", break_blocks(html)),
    };
    format!("<div class=\"{scope}\">\r\n<div>\r\n{inner}</body>\r\n</div>\r\n")
}

/// The writer of Exchange's HTML converter puts a line break after each block element and a blank and a line break after an image.
fn break_blocks(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 16);
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail.find('>').map_or(tail.len(), |e| e + 1);
        out.push_str(&tail[..end]);
        let tag = tail[..end].to_ascii_lowercase();
        // Whitespace between two tags is only the source's own line break.
        let gap = tail[end..].find('<').filter(|&g| tail[end..][..g].trim().is_empty() && g > 0);
        let next_is_tag = tail[end..].starts_with('<') || gap.is_some();
        if next_is_tag && tag.starts_with("<img") {
            out.push_str(" \r\n");
        } else if next_is_tag && (tag.starts_with("</p") || tag.starts_with("</div") || tag.starts_with("</table") || tag.starts_with("</ul") || tag.starts_with("</ol") || tag.starts_with("</li") || tag.starts_with("</h")) {
            out.push_str("\r\n");
        }
        rest = &tail[end..];
        if let Some(g) = gap
            && (tag.starts_with("</") || tag.starts_with("<img"))
        {
            rest = &rest[g..];
        }
    }
    out.push_str(rest);
    out
}

/// The text of a body that is nothing but escaped text and `<br>` inside one `div` (what the EWS renderer makes of a plain-text body).
fn plain_text_of(html: &str) -> Option<String> {
    let inner = html.strip_prefix("<div>")?.strip_suffix("</div>")?;
    let flat = inner.replace("<br>\n", "\n");
    if flat.contains('<') {
        return None;
    }
    Some(flat.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&"))
}

/// The inline image members of the request's `ItemShape` (`InlineImageUrlTemplate`, `InlineImageUrlOnLoadTemplate`,
/// `InlineImageCustomDataTemplate`).
#[derive(Debug, Clone, Default)]
pub struct InlineImages {
    pub url: String,
    pub on_load: String,
    pub custom: String,
}

impl InlineImages {
    /// Reads the members from a request body (`ItemShape` at the top or below it); `None` without a URL template.
    pub fn from_request(body: &Value) -> Option<Self> {
        let shape = body.get("ItemShape")?;
        let get = |k: &str| shape.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let me = Self { url: get("InlineImageUrlTemplate"), on_load: get("InlineImageUrlOnLoadTemplate"), custom: get("InlineImageCustomDataTemplate") };
        (!me.url.is_empty()).then_some(me)
    }
}

fn escape_id(id: &str) -> String {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
    // `Uri.EscapeDataString`: everything but the unreserved characters.
    const SET: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
    utf8_percent_encode(id, SET).to_string()
}

/// Rewrites the `cid:` images of one HTML body that name an attachment of the item (`HtmlBodyCallback.ProcessInlineImageRef`):
/// the original `cid:` goes to `originalSrc`, `src` becomes the URL template with `{id}` replaced by the escaped attachment id,
/// `onload` is the well-known loader, `data-custom` the custom data template. The loader fetches the image by that id.
fn rewrite_cid_images(html: &str, atts: &[(String, String)], t: &InlineImages) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(i) = rest.to_ascii_lowercase().find("<img") {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail.find('>').map_or(tail.len(), |e| e + 1);
        let tag = &tail[..end];
        out.push_str(&rewrite_img(tag, atts, t));
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn rewrite_img(tag: &str, atts: &[(String, String)], t: &InlineImages) -> String {
    let lower = tag.to_ascii_lowercase();
    let Some(s) = lower.find("src=\"cid:") else { return tag.to_owned() };
    let vstart = s + 5;
    let Some(vlen) = tag[vstart..].find('"') else { return tag.to_owned() };
    let src = &tag[vstart..vstart + vlen];
    let cid = &src[4..];
    let Some((_, id)) = atts.iter().find(|(c, _)| c.eq_ignore_ascii_case(cid)) else { return tag.to_owned() };
    let esc = escape_id(id);
    let mut extra = format!(" originalSrc=\"{src}\"");
    if t.on_load == "InlineImageLoader.GetLoader().Load(this)" {
        extra.push_str(&format!(" onload=\"{}\"", t.on_load));
    }
    if !t.custom.is_empty() {
        extra.push_str(&format!(" data-custom=\"{}\"", t.custom.replace("{id}", &esc)));
    }
    let new_src = format!("src=\"{}\"", t.url.replace("{id}", &esc));
    let mut r = String::new();
    r.push_str(&tag[..s]);
    r.push_str(&new_src);
    r.push_str(&extra);
    r.push_str(&tag[vstart + vlen + 1..]);
    r
}

/// Applies `rewrite_cid_images` to every item of an answer that has HTML bodies and `Attachments` with content ids.
pub fn inline_images(v: &mut Value, t: &InlineImages) {
    match v {
        Value::Object(o) => {
            let atts: Vec<(String, String)> = o
                .get("Attachments")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| Some((x.get("ContentId")?.as_str()?.to_owned(), x.pointer("/AttachmentId/Id")?.as_str()?.to_owned())))
                        .collect()
                })
                .unwrap_or_default();
            if !atts.is_empty() {
                for key in ["Body", "UniqueBody", "NormalizedBody"] {
                    if let Some(Value::Object(b)) = o.get_mut(key)
                        && b.get("BodyType").and_then(Value::as_str) == Some("HTML")
                        && let Some(Value::String(html)) = b.get_mut("Value")
                    {
                        *html = rewrite_cid_images(html, &atts, t);
                    }
                }
            }
            o.values_mut().for_each(|x| inline_images(x, t));
        }
        Value::Array(a) => a.iter_mut().for_each(|x| inline_images(x, t)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Text between the rows of a table: html5ever (also the parser of ammonia) logs "foster parenting not implemented"
    /// but does move it in front of the table, as browsers do; the filter keeps all of it.
    #[test]
    fn text_misplaced_in_a_table_is_kept() {
        let (h, _) = filter("<table><tr><td>cell</td></tr>stray text<tr><td>c2</td></tr></table><p>after</p>", true);
        for w in ["stray text", "cell", "c2", "after"] {
            assert!(h.contains(w), "{w} lost in {h}");
        }
        assert!(h.find("stray text") < h.find("cell"), "{h}");
    }

    #[test]
    fn active_content_is_removed() {
        let (h, _) = filter(
            r#"<p onclick="x()" style="color:red">hi<script>alert(1)</script><iframe src="https://e/"></iframe><a href="javascript:alert(1)">l</a><a href="https://e/">m</a><form><input></form><object data="x"></object></p>"#,
            true,
        );
        for bad in ["script", "onclick", "iframe", "javascript", "<form", "<input", "<object"] {
            assert!(!h.contains(bad), "{bad} in {h}");
        }
        assert!(h.contains("color:red") && h.contains(r#"href="https://e/""#) && h.contains(r#"target="_blank""#) && h.contains("noopener"), "{h}");
    }

    #[test]
    fn styles_that_load_or_run_are_dropped() {
        for style in ["background:url(https://e/x)", "width:expression(alert(1))", "b\\61 ckground:u\\72l(x)", "@import 'x'"] {
            let (h, _) = filter(&format!(r#"<div style="{style}">x</div>"#), true);
            assert!(!h.contains("style="), "{style} -> {h}");
        }
    }

    #[test]
    fn external_images_are_blocked_and_reported() {
        let (h, o) = filter(r#"<img src="https://tracker/p.gif"><img src="cid:a@b"><img src="data:image/png;base64,AAAA"><img src="data:text/html,x">"#, true);
        assert!(!h.contains("tracker") && h.contains("cid:a@b") && h.contains("data:image/png") && !h.contains("text/html"), "{h}");
        assert!(o.blocked_images);
        let (h, _) = filter(r#"<img src="https://tracker/p.gif">"#, false);
        assert!(h.contains("tracker"));
    }

    #[test]
    fn bodies_in_an_answer_are_filtered_in_place() {
        let mut v = json!({"Items": [{"Body": {"BodyType": "HTML", "Value": "<b>x</b><script>1</script><img src='http://t/p'>"}, "UniqueBody": {"BodyType": "Text", "Value": "<script>"}}]});
        filter_bodies(&mut v, false);
        let it = &v["Items"][0];
        assert_eq!(it["HasBlockedImages"], true);
        assert!(!it["Body"]["Value"].as_str().unwrap().contains("script"));
        assert_eq!(it["UniqueBody"]["Value"], "<script>", "text bodies are not HTML");
    }

    #[test]
    fn cid_images_load_through_the_inline_image_templates() {
        let t = InlineImages { url: "data:image/gif;base64,R0lG".into(), on_load: "InlineImageLoader.GetLoader().Load(this)".into(), custom: "{id}".into() };
        let mut v = json!({"Items": [{"Attachments": [{"ContentId": "img1@x", "AttachmentId": {"Id": "AAA+/="}}],
            "UniqueBody": {"BodyType": "HTML", "Value": "<p>a</p><img width=\"16\" src=\"cid:img1@x\" alt=\"x\"><img src=\"cid:other\">"}}]});
        inline_images(&mut v, &t);
        let h = v["Items"][0]["UniqueBody"]["Value"].as_str().unwrap();
        assert!(h.contains("originalSrc=\"cid:img1@x\"") && h.contains("src=\"data:image/gif;base64,R0lG\"") && h.contains("onload=\"InlineImageLoader.GetLoader().Load(this)\"") && h.contains("data-custom=\"AAA%2B%2F%3D\""), "{h}");
        assert!(h.contains("<img src=\"cid:other\">"), "an image of no attachment stays: {h}");
    }

    #[test]
    fn trusted_sender_keeps_images_and_scope_wraps_bodies() {
        let mut v = json!({"Items": [{"BlockStatus": false, "Body": {"BodyType": "HTML", "Value": "<p>a</p><img src='http://t/p'>"}}]});
        filter_bodies(&mut v, true);
        assert!(v["Items"][0].get("HasBlockedImages").is_none());
        scope_bodies(&mut v, "rps_x");
        let b = v["Items"][0]["Body"]["Value"].as_str().unwrap();
        assert!(b.starts_with("<div class=\"rps_x\">\r\n<div>\r\n"), "{b}");
        assert!(b.ends_with("</body>\r\n</div>\r\n"), "{b}");
        let mut t = json!({"Body": {"BodyType": "HTML", "Value": "<div>a  b<br>\nc</div>"}});
        scope_bodies(&mut t, "s");
        assert!(t["Body"]["Value"].as_str().unwrap().contains("a&nbsp; b<br>\r\nc"));
    }
}
