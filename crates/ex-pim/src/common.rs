use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyKind {
    #[default]
    Text,
    Html,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Body {
    pub kind: BodyKind,
    pub text: String,
}

impl Body {
    pub fn text(t: impl Into<String>) -> Self {
        Body { kind: BodyKind::Text, text: t.into() }
    }
    pub fn html(t: impl Into<String>) -> Self {
        Body { kind: BodyKind::Html, text: t.into() }
    }
    /// Plain-text rendition (tags stripped for HTML bodies).
    pub fn as_plain(&self) -> String {
        match self.kind {
            BodyKind::Text => self.text.clone(),
            BodyKind::Html => strip_html(&self.text),
        }
    }
    /// HTML rendition (escaped text for plain bodies).
    pub fn as_html(&self) -> String {
        match self.kind {
            BodyKind::Html => self.text.clone(),
            BodyKind::Text => {
                let esc = self.text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
                format!("<html><body>{}</body></html>", esc.replace("\r\n", "\n").replace('\n', "<br>\n"))
            }
        }
    }
}

fn strip_html(h: &str) -> String {
    let mut out = String::with_capacity(h.len());
    let mut in_tag = false;
    let lower = h.to_ascii_lowercase();
    let mut skip_until: Option<&str> = None;
    let bytes = h.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(end) = skip_until {
            // Bytes: `i` steps over the bytes of a multibyte character here.
            if lower.as_bytes()[i..].starts_with(end.as_bytes()) {
                i += end.len();
                skip_until = None;
                in_tag = false;
            } else {
                i += 1;
            }
            continue;
        }
        if c == b'<' {
            // Comments and the head are not text (Exchange's HTML-to-text keeps neither).
            if lower[i..].starts_with("<!--") {
                skip_until = Some("-->");
            } else if lower[i..].starts_with("<head>") || lower[i..].starts_with("<head ") {
                skip_until = Some("</head>");
            } else if lower[i..].starts_with("<style") {
                skip_until = Some("</style>");
            } else if lower[i..].starts_with("<script") {
                skip_until = Some("</script>");
            } else if lower[i..].starts_with("<br") || lower[i..].starts_with("</p") || lower[i..].starts_with("</div") {
                out.push('\n');
            }
            in_tag = true;
        } else if c == b'>' && in_tag {
            in_tag = false;
        } else if !in_tag {
            let ch_len = h[i..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&h[i..i + ch_len]);
            i += ch_len;
            continue;
        }
        i += 1;
    }
    out.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&").trim().to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sensitivity {
    #[default]
    Normal,
    Personal,
    Private,
    Confidential,
}

impl Sensitivity {
    /// EWS element value.
    pub fn ews_name(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Personal => "Personal",
            Self::Private => "Private",
            Self::Confidential => "Confidential",
        }
    }
    pub fn from_ews(s: &str) -> Option<Self> {
        [Self::Normal, Self::Personal, Self::Private, Self::Confidential].into_iter().find(|v| v.ews_name().eq_ignore_ascii_case(s.trim()))
    }
    /// EAS value (0 normal, 1 personal, 2 private, 3 confidential).
    pub fn eas(self) -> i64 {
        self as i64
    }
    pub fn from_eas(v: i64) -> Self {
        match v {
            1 => Self::Personal,
            2 => Self::Private,
            3 => Self::Confidential,
            _ => Self::Normal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Importance {
    Low,
    #[default]
    Normal,
    High,
}

impl Importance {
    pub fn is_normal(&self) -> bool {
        *self == Self::Normal
    }
    pub fn ews_name(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Normal => "Normal",
            Self::High => "High",
        }
    }
    pub fn from_ews(s: &str) -> Option<Self> {
        [Self::Low, Self::Normal, Self::High].into_iter().find(|v| v.ews_name().eq_ignore_ascii_case(s.trim()))
    }
    /// EAS value (0 low, 1 normal, 2 high).
    pub fn eas(self) -> i64 {
        self as i64
    }
    pub fn from_eas(v: i64) -> Self {
        match v {
            0 => Self::Low,
            2 => Self::High,
            _ => Self::Normal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Weekday {
    Sunday,
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
}

pub const ALL_DAYS: [Weekday; 7] =
    [Weekday::Sunday, Weekday::Monday, Weekday::Tuesday, Weekday::Wednesday, Weekday::Thursday, Weekday::Friday, Weekday::Saturday];
pub const WEEKDAYS: [Weekday; 5] = [Weekday::Monday, Weekday::Tuesday, Weekday::Wednesday, Weekday::Thursday, Weekday::Friday];
pub const WEEKEND_DAYS: [Weekday; 2] = [Weekday::Sunday, Weekday::Saturday];

impl Weekday {
    pub fn name(self) -> &'static str {
        ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"][self as usize]
    }
    pub fn parse(s: &str) -> Option<Self> {
        ALL_DAYS.into_iter().find(|d| d.name().eq_ignore_ascii_case(s.trim()))
    }
    /// EAS day-of-week bit (Sunday = 1 ... Saturday = 64).
    pub fn bit(self) -> u32 {
        1 << (self as u32)
    }
    pub fn mask(days: &[Weekday]) -> u32 {
        days.iter().fold(0, |m, d| m | d.bit())
    }
    pub fn from_mask(mask: u32) -> Vec<Weekday> {
        ALL_DAYS.into_iter().filter(|d| mask & d.bit() != 0).collect()
    }
}

#[cfg(test)]
mod strip_html_tests {
    use super::*;

    #[test]
    fn multibyte_text_inside_a_skipped_region_does_not_panic() {
        let h = "a<!-- \u{e9}\u{feff}\u{4e2d}\u{1f600} -->b<style>.x{content:\"\u{e9}\"}</style>c<head>\u{e9}</head>d<script>\u{1f600}</script>e";
        assert_eq!(strip_html(h), "abcde");
        assert_eq!(strip_html("<p>\u{feff}caf\u{e9}</p>"), "\u{feff}caf\u{e9}");
    }

    #[test]
    fn html_body_as_plain_skips_comments_and_head() {
        let b = Body { kind: BodyKind::Html, text: "<html><head><!--[if gte mso 9]><xml><w:A>false</w:A></xml><![endif]--><title>x</title></head><body><p>Agenda.</p></body></html>".into() };
        assert_eq!(b.as_plain().trim(), "Agenda.");
    }
}
