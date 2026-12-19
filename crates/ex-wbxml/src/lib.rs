//! WBXML 1.3 codec and the ActiveSync code pages, as Exchange 15.2 uses them.
//!
//! Wire profile (see `analysis/11-activesync.md` section 4):
//! * header `03 01 6A 00` (version 1.3, unknown public id, UTF-8, empty string table);
//! * tags are `(code page, token)` pairs; `SWITCH_PAGE` is emitted only when the page changes;
//! * no attributes, no string table references, no literal tags;
//! * text is `STR_I`, binary payloads are `OPAQUE`, elements without content are a bare tag byte.
//!
//! The code-page tables are generated at build time from `data/wbxml-codepages.tsv`
//! (a copy of `analysis/schemas/activesync/wbxml-codepages.tsv`).
//!
//! The decoder never panics on malformed input and enforces [`Limits`] on size, depth and node count.

mod decode;
mod element;
mod encode;

pub use decode::{Limits, decode, decode_lenient, decode_with};
pub use element::Element;
pub use encode::encode;

include!(concat!(env!("OUT_DIR"), "/tables.rs"));

/// The fixed document header Exchange writes and requires.
pub const HEADER: [u8; 4] = [0x03, 0x01, 0x6A, 0x00];

/// Global WBXML tokens.
pub(crate) mod token {
    pub const SWITCH_PAGE: u8 = 0x00;
    pub const END: u8 = 0x01;
    pub const STR_I: u8 = 0x03;
    pub const OPAQUE: u8 = 0xC3;
}

/// Decoding failure. Every variant is a client error (HTTP 400 / ActiveSync status 102 `InvalidWBXML`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("input ends in the middle of a document")]
    UnexpectedEof,
    #[error("unsupported WBXML header (version {version:#04x}, public id {public_id:#04x}, charset {charset:#04x})")]
    BadHeader { version: u8, public_id: u8, charset: u8 },
    #[error("string table is not supported")]
    StringTable,
    #[error("attributes are not supported")]
    Attributes,
    #[error("unsupported WBXML token {0:#04x}")]
    UnsupportedToken(u8),
    #[error("unknown tag token {token:#04x} on code page {page}")]
    UnknownTag { page: u8, token: u8 },
    #[error("consecutive SWITCH_PAGE tokens")]
    ConsecutiveSwitchPage,
    #[error("content outside of an element")]
    StrayContent,
    #[error("unbalanced END token")]
    UnbalancedEnd,
    #[error("document has no root element")]
    NoRoot,
    #[error("trailing bytes after the root element")]
    TrailingData,
    #[error("document is larger than the {0} byte limit")]
    TooLarge(usize),
    #[error("elements are nested deeper than {0} levels")]
    TooDeep(usize),
    #[error("document has more than {0} elements")]
    TooManyNodes(usize),
    #[error("multi-byte integer is too large")]
    BadLength,
}

/// A WBXML tag identity: code page and token (5..=0x3F).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Tag {
    pub page: u8,
    pub token: u8,
}

impl Tag {
    pub const fn new(page: u8, token: u8) -> Self {
        Tag { page, token }
    }

    /// The tag name from the code-page table (`None` for tokens the table does not know).
    pub fn name(self) -> Option<&'static str> {
        let (_, _, tags) = PAGES.iter().find(|(p, _, _)| *p == self.page)?;
        tags.binary_search_by_key(&self.token, |(t, _)| *t).ok().map(|i| tags[i].1)
    }

    /// Namespace string such as `AirSync:` for the tag's page.
    pub fn namespace(self) -> Option<&'static str> {
        PAGES.iter().find(|(p, _, _)| *p == self.page).map(|(_, ns, _)| *ns)
    }

    /// All known tags of a code page, in token order.
    pub fn page_tags(page: u8) -> Vec<Tag> {
        PAGES
            .iter()
            .find(|(p, _, _)| *p == page)
            .map(|(_, _, tags)| tags.iter().map(|(t, _)| Tag::new(page, *t)).collect())
            .unwrap_or_default()
    }

    /// Looks a tag up by namespace (with or without the trailing colon, case-insensitive) and name.
    pub fn lookup(namespace: &str, name: &str) -> Option<Tag> {
        let ns = namespace.trim_end_matches(':');
        let (page, _, tags) = PAGES.iter().find(|(_, n, _)| n.trim_end_matches(':').eq_ignore_ascii_case(ns))?;
        tags.iter().find(|(_, n)| *n == name).map(|(t, _)| Tag::new(*page, *t))
    }
}

impl std::fmt::Debug for Tag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.namespace(), self.name()) {
            (Some(ns), Some(n)) => write!(f, "{ns}{n}"),
            _ => write!(f, "<{}:{:#04x}>", self.page, self.token),
        }
    }
}

impl std::fmt::Display for Tag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.name() {
            Some(n) => f.write_str(n),
            None => write!(f, "<{}:{:#04x}>", self.page, self.token),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_generated() {
        assert_eq!(tags::airsync::SYNC, Tag::new(0, 5));
        assert_eq!(tags::folderhierarchy::FOLDER_SYNC, Tag::new(7, 0x16));
        assert_eq!(tags::folderhierarchy::SYNC_KEY.name(), Some("SyncKey"));
        assert_eq!(tags::airsync::SYNC.namespace(), Some("AirSync:"));
        assert_eq!(Tag::lookup("Provision:", "eas-provisioningdoc"), Some(Tag::new(14, 0x0D)));
        assert_eq!(Tag::lookup("airsyncbase", "Body"), Some(tags::airsyncbase::BODY));
        assert_eq!(Tag::new(0, 0x3F).name(), None);
        assert_eq!(tags::email::MIME_SIZE, Tag::new(2, 0x38));
        assert_eq!(tags::email::CC.name(), Some("CC"));
        assert_eq!(tags::composemail::MIME, Tag::new(21, 0x10));
    }

    #[test]
    fn copy_matches_analysis_source() {
        // The analysis copy is the source of truth; keep the crate-local copy in sync when it is present.
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../analysis/schemas/activesync/wbxml-codepages.tsv");
        if let Ok(orig) = std::fs::read_to_string(src) {
            let ours = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data/wbxml-codepages.tsv")).unwrap();
            assert_eq!(orig, ours, "data/wbxml-codepages.tsv is out of date; copy it from analysis/schemas/activesync/");
        }
    }
}
