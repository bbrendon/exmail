use crate::{Element, Error, Tag, token};

/// Resource limits for [`decode_with`].
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Maximum document size in bytes.
    pub max_size: usize,
    /// Maximum element nesting depth.
    pub max_depth: usize,
    /// Maximum number of elements.
    pub max_nodes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        // Exchange accepts 10 MB request bodies (`maxRequestLength`); mail with attachments is the big case.
        Limits { max_size: 16 * 1024 * 1024, max_depth: 64, max_nodes: 500_000 }
    }
}

/// Decodes a WBXML document with the default [`Limits`].
pub fn decode(data: &[u8]) -> Result<Element, Error> {
    decode_with(data, Limits::default())
}

/// Decodes a WBXML document into its root element.
pub fn decode_with(data: &[u8], limits: Limits) -> Result<Element, Error> {
    decode_inner(data, limits, false)
}

/// Like [`decode`], but bytes after the closed root element are ignored (the lab's ActiveSync handler reads one
/// document from the request stream and never looks at what follows).
pub fn decode_lenient(data: &[u8]) -> Result<Element, Error> {
    decode_inner(data, Limits::default(), true)
}

fn decode_inner(data: &[u8], limits: Limits, allow_trailing: bool) -> Result<Element, Error> {
    if data.len() > limits.max_size {
        return Err(Error::TooLarge(limits.max_size));
    }
    let mut r = Reader { data, pos: 0 };
    let version = r.byte()?;
    let public_id = r.byte()?;
    let charset = r.byte()?;
    if !(1..=3).contains(&version) || public_id != 0x01 || charset != 0x6A {
        return Err(Error::BadHeader { version, public_id, charset });
    }
    if r.mb_u32()? != 0 {
        return Err(Error::StringTable);
    }

    let mut page = 0u8;
    let mut last_was_switch = false;
    let mut stack: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    let mut nodes = 0usize;

    while root.is_none() {
        if r.pos >= data.len() {
            return Err(if stack.is_empty() { Error::NoRoot } else { Error::UnexpectedEof });
        }
        let b = r.byte()?;
        let was_switch = std::mem::replace(&mut last_was_switch, false);
        match b {
            token::SWITCH_PAGE => {
                if was_switch {
                    return Err(Error::ConsecutiveSwitchPage);
                }
                page = r.byte()?;
                last_was_switch = true;
            }
            token::END => {
                let done = stack.pop().ok_or(Error::UnbalancedEnd)?;
                attach(&mut stack, &mut root, done);
            }
            token::STR_I => {
                let rest = &data[r.pos..];
                let end = rest.iter().position(|&c| c == 0).ok_or(Error::UnexpectedEof)?;
                let s = String::from_utf8_lossy(&rest[..end]);
                r.pos += end + 1;
                let top = stack.last_mut().ok_or(Error::StrayContent)?;
                match &mut top.text {
                    Some(t) => t.push_str(&s),
                    None => top.text = Some(s.into_owned()),
                }
            }
            token::OPAQUE => {
                let len = r.mb_u32()? as usize;
                if len > data.len() - r.pos {
                    return Err(Error::UnexpectedEof);
                }
                let bytes = &data[r.pos..r.pos + len];
                r.pos += len;
                let top = stack.last_mut().ok_or(Error::StrayContent)?;
                match &mut top.opaque {
                    Some(o) => o.extend_from_slice(bytes),
                    None => top.opaque = Some(bytes.to_vec()),
                }
            }
            _ if b & 0x80 != 0 => {
                // Attribute bit, or a global token with the high bits set (STR_T, EXT_T, LITERAL_A, ...).
                return Err(if b & 0x3F >= 5 && b != 0x83 && b != 0xC4 { Error::Attributes } else { Error::UnsupportedToken(b) });
            }
            _ => {
                let tok = b & 0x3F;
                if tok < 5 {
                    // LITERAL, ENTITY, EXT_I_*, PI, LITERAL_C (all unsupported global tokens).
                    return Err(Error::UnsupportedToken(b));
                }
                nodes += 1;
                if nodes > limits.max_nodes {
                    return Err(Error::TooManyNodes(limits.max_nodes));
                }
                let el = Element::new(Tag::new(page, tok));
                if b & 0x40 != 0 {
                    if stack.len() >= limits.max_depth {
                        return Err(Error::TooDeep(limits.max_depth));
                    }
                    stack.push(el);
                } else {
                    if stack.len() >= limits.max_depth {
                        return Err(Error::TooDeep(limits.max_depth));
                    }
                    attach(&mut stack, &mut root, el);
                }
            }
        }
    }
    if r.pos != data.len() && !allow_trailing {
        return Err(Error::TrailingData);
    }
    root.ok_or(Error::NoRoot)
}

fn attach(stack: &mut [Element], root: &mut Option<Element>, el: Element) {
    match stack.last_mut() {
        Some(parent) => parent.children.push(el),
        None => *root = Some(el),
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8, Error> {
        let b = *self.data.get(self.pos).ok_or(Error::UnexpectedEof)?;
        self.pos += 1;
        Ok(b)
    }

    /// WBXML multi-byte integer (7 bits per byte, high bit = continuation), at most 32 bits.
    fn mb_u32(&mut self) -> Result<u32, Error> {
        let mut v: u32 = 0;
        for _ in 0..5 {
            let b = self.byte()?;
            v = v.checked_mul(128).ok_or(Error::BadLength)? | u32::from(b & 0x7F);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(Error::BadLength)
    }
}
