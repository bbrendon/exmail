//! Messages Outlook writes in Rich Text: PidTagRtfCompressed is the body the message stores, the message file carries it
//! converted to HTML and plain text.
//!

use crate::mimeview::Att;
use crate::props::PropValue;
use crate::pv::PropMap;

/// The key of a mail item's `props` that holds the digest of the body made from the item's PidTagRtfCompressed. While the
/// message file still has that body the RTF is the native one; another client's change of the body makes it stale.
pub const RTF_KEY: &str = "rtf_body";
pub const RTF: u16 = 0x1009;
pub const RENDERING_POSITION: u16 = 0x370B;

/// The HTML (none for encapsulated plain text) and the plain text of a compressed RTF body.
pub fn convert(compressed: &[u8]) -> Option<(Option<String>, String)> {
    let rtf = ex_smtp::template_body::rtf_decompress(compressed)?;
    Some(match ex_smtp::template_body::rtf_body(&rtf) {
        (true, html) => {
            let text = ex_smtp::template_body::rtf_text(&rtf).unwrap_or_else(|| crate::view::strip_html(&html));
            (Some(html), text)
        }
        (false, text) => (None, text),
    })
}

/// A digest of a body that does not depend on its white space (the message file keeps other line ends).
pub fn digest(body: &str) -> String {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in body.bytes().filter(|b| !b.is_ascii_whitespace()) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

const PLACE: &str = "<img src=\"objattph://\">";

fn is_image(a: &Att) -> bool {
    let by_name = std::path::Path::new(&a.name).extension().is_some_and(|e| ["jpg", "jpeg", "jpe", "gif", "bmp", "png"].iter().any(|x| e.eq_ignore_ascii_case(x)));
    by_name || ["image/jpeg", "image/pjpeg", "image/gif", "image/bmp", "image/png", "image/x-png"].iter().any(|t| a.content_type.eq_ignore_ascii_case(t))
}

/// Puts the attachments where the RTF has them: every place takes the next attachment by rendering position, an image is
/// shown, any other file becomes a link. Attachments nobody gave a position stand in their own order.
pub fn place_attachments(html: &str, atts: &mut [(u32, Att, PropMap)]) -> String {
    if !html.contains(PLACE) {
        return html.to_owned();
    }
    let position = |x: &PropMap| match x.get(&RENDERING_POSITION) {
        Some(PropValue::I32(p)) => Some(*p),
        _ => None,
    };
    let known = atts.iter().any(|(_, _, x)| position(x).is_some());
    let mut order: Vec<(i32, usize)> = atts.iter().enumerate().map(|(i, (_, _, x))| (if known { position(x).unwrap_or(-1) } else { i as i32 }, i)).filter(|(p, _)| *p >= 0).collect();
    order.sort_unstable();
    let mut next = order.into_iter();
    let mut out = String::with_capacity(html.len());
    for (i, part) in html.split(PLACE).enumerate() {
        if i > 0 {
            match next.next() {
                Some((_, at)) => {
                    let a = &mut atts[at].1;
                    let id = a.content_id.clone().filter(|c| !c.is_empty()).unwrap_or_else(|| format!("{}@rtf", uuid::Uuid::new_v4().simple()));
                    a.content_id = Some(id.clone());
                    let id = id.trim_matches(['<', '>']).replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
                    if is_image(a) {
                        a.inline = true;
                        out.push_str(&format!("<img src=\"cid:{id}\">"));
                    } else {
                        let name = if a.name.is_empty() { "Attachment" } else { &a.name };
                        out.push_str(&format!("<a href=\"cid:{id}\">{}</a>", ex_smtp::forward::escape(name)));
                    }
                }
                None => out.push_str(PLACE),
            }
        }
        out.push_str(part);
    }
    out
}

/// The rendering positions of a stored Rich Text message's attachments: the order `place_attachments` gave them.
pub fn set_positions(html: &str, atts: &mut [(u32, Att, PropMap)]) {
    for (_, a, extra) in atts {
        let at = a.content_id.as_deref().filter(|c| !c.is_empty()).and_then(|c| html.find(&format!("\"cid:{}\"", c.trim_matches(['<', '>']))));
        extra.insert(RENDERING_POSITION, PropValue::I32(at.and_then(|p| i32::try_from(p).ok()).unwrap_or(-1)));
    }
}
