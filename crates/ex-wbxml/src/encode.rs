use crate::{Element, HEADER, token};

/// Encodes a document the way Exchange's `WbxmlWriter` does: header `03 01 6A 00`, `SWITCH_PAGE` only on
/// page changes, bare tag bytes for elements without content, `STR_I` text, `OPAQUE` payloads, `END`.
pub fn encode(root: &Element) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(&HEADER);
    let mut page = 0u8;
    // Explicit stack (element, index of the next child) so deep trees cannot overflow the call stack.
    let mut stack: Vec<(&Element, usize)> = Vec::new();
    open(&mut out, &mut page, root, &mut stack);
    while let Some((el, idx)) = stack.last_mut() {
        if let Some(child) = el.children.get(*idx) {
            *idx += 1;
            open(&mut out, &mut page, child, &mut stack);
        } else {
            out.push(token::END);
            stack.pop();
        }
    }
    out
}

fn has_content(e: &Element) -> bool {
    !e.children.is_empty() || e.text.as_ref().is_some_and(|t| !t.is_empty()) || e.opaque.as_ref().is_some_and(|o| !o.is_empty())
}

fn open<'a>(out: &mut Vec<u8>, page: &mut u8, e: &'a Element, stack: &mut Vec<(&'a Element, usize)>) {
    if e.tag.page != *page {
        out.extend_from_slice(&[token::SWITCH_PAGE, e.tag.page]);
        *page = e.tag.page;
    }
    let content = has_content(e);
    out.push((e.tag.token & 0x3F) | if content { 0x40 } else { 0 });
    if !content {
        return;
    }
    if let Some(t) = e.text.as_deref().filter(|t| !t.is_empty()) {
        out.push(token::STR_I);
        out.extend(t.bytes().filter(|&b| b != 0));
        out.push(0);
    }
    if let Some(o) = e.opaque.as_deref().filter(|o| !o.is_empty() && e.inline) {
        // A NUL would end the string early; Exchange's stream copy never contains one for MIME.
        out.push(token::STR_I);
        out.extend(o.iter().copied().filter(|&b| b != 0));
        out.push(0);
    }
    if let Some(o) = e.opaque.as_deref().filter(|o| !o.is_empty() && !e.inline) {
        out.push(token::OPAQUE);
        write_mb_u32(out, o.len() as u32);
        out.extend_from_slice(o);
    }
    stack.push((e, 0));
}

fn write_mb_u32(out: &mut Vec<u8>, v: u32) {
    let mut groups = [0u8; 5];
    let mut n = 0;
    let mut v = v;
    loop {
        groups[n] = (v & 0x7F) as u8;
        n += 1;
        v >>= 7;
        if v == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        out.push(groups[i] | if i > 0 { 0x80 } else { 0 });
    }
}
