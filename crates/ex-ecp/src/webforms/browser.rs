//! `Request.Browser` as far as the control panel's pages depend on it (analysis/119-ecp-uplevel-trace.md).
//!
//! ASP.NET: the browser definition files of the framework (`Config\Browsers\*.browser`: the control panel's own
//! `App_Browsers` file only adds control adapters). Only a definition that names `HtmlTextWriter` (Mozilla, Opera,
//! BlackBerry, UCBrowser) gives the uplevel rendering; everything else keeps `Default`'s `Html32TextWriter`,
//! `ecmascriptversion` 0.0 and `w3cdomversion` 0.0. The patterns are matched case sensitively (`RegexWorker`).

/// The parts of `HttpBrowserCapabilities` that change a page.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Browser {
    /// `HtmlTextWriter`, `EcmaScriptVersion` >= 1.2 and `W3CDomVersion` >= 1: the three go together in the definitions.
    pub uplevel: bool,
    /// `IsBrowser("IE")`, with its `MajorVersion`.
    pub ie_major: Option<u32>,
    /// The agent has `Trident` in any case (`Util.IsIE` asks this first).
    pub trident: bool,
    pub chrome: bool,
    pub safari: bool,
    pub firefox: bool,
}

/// `<name>(\d+)(\.` after `prefix`: the digits of the first occurrence that is followed by a number and a dot.
fn version_after(ua: &str, prefix: &str) -> Option<u32> {
    ua.match_indices(prefix).find_map(|(i, m)| {
        let rest = &ua[i + m.len()..];
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        (n > 0 && rest.as_bytes().get(n) == Some(&b'.')).then(|| rest[..n].parse().unwrap_or(u32::MAX))
    })
}

/// `ie.browser`, `InternetExplorer`: `Trident/(?'layoutVersion'[7-9]|0*[1-9]\d+)(\.\d+)?;(.*;)?\s*rv:(\d+)(\.\d+)`,
/// and neither `MSIE ` nor `IEMobile`.
fn internet_explorer(ua: &str) -> bool {
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    if ua.contains("MSIE ") || ua.contains("IEMobile") {
        return false;
    }
    ua.match_indices("Trident/").any(|(i, m)| {
        let rest = &ua[i + m.len()..];
        let n = digits(rest);
        let layout = &rest[..n];
        if !(matches!(layout, "7" | "8" | "9") || layout.trim_start_matches('0').len() >= 2) {
            return false;
        }
        let mut rest = &rest[n..];
        if let Some(minor) = rest.strip_prefix('.').filter(|r| digits(r) > 0) {
            rest = &minor[digits(minor)..];
        }
        let Some(rest) = rest.strip_prefix(';') else { return false };
        rest.match_indices("rv:").any(|(k, rv)| {
            let before = rest[..k].trim_end();
            let version = &rest[k + rv.len()..];
            let major = digits(version);
            (before.is_empty() || before.ends_with(';')) && major > 0 && version[major..].strip_prefix('.').is_some_and(|m| digits(m) > 0)
        })
    })
}

impl Browser {
    pub fn from_user_agent(ua: &str) -> Browser {
        let mut b = Browser { trident: ua.to_ascii_lowercase().contains("trident"), ..Browser::default() };
        // `Default.browser`'s children in the order of `BrowserCapabilitiesFactory.DefaultProcess`: BlackBerry, Opera,
        // GenericDownlevel, Mozilla, UCBrowser; the first that matches wins
        let blackberry = ua.match_indices("BlackBerry").any(|(i, m)| {
            let rest = &ua[i + m.len()..];
            let name = rest.bytes().take_while(|c| c.is_ascii_alphanumeric() || *c == b'_').count();
            name > 0 && rest[name..].starts_with('/') && version_after(&rest[name..], "/").is_some()
        });
        if blackberry || version_after(ua, "Opera ").is_some() || version_after(ua, "Opera/").is_some() {
            b.uplevel = true;
            return b;
        }
        if !ua.contains("Mozilla") {
            b.uplevel = version_after(ua, "UC Browser ").is_some() || version_after(ua, "UCWEB").is_some();
            return b;
        }
        b.uplevel = true;
        // Mozilla's children: IE, InternetExplorer, Firefox, WebKit (Chrome, Safari), IEMobile
        if let Some(v) = version_after(ua, "MSIE ").filter(|_| !ua.contains("IEMobile")) {
            b.ie_major = Some(v);
        } else if internet_explorer(ua) {
            // `InternetExplorer`: not `IE` for `IsBrowser`; `Util.IsIE` finds it by `Trident`
        } else if version_after(ua, "Firefox/").is_some() {
            b.firefox = true;
        } else if ua.contains("AppleWebKit") {
            b.chrome = version_after(ua, "Chrome/").is_some();
            b.safari = ua.contains("Safari") && !ua.contains("Chrome") && !ua.contains("Android");
        }
        b
    }

    /// `Util.IsIE`.
    pub fn is_ie(&self) -> bool {
        self.trident || self.ie_major.is_some()
    }

    /// `ErrorHandlingModule.Application_PostAcquireRequestState`: Internet Explorer before 7 gets `browsernotsupported`.
    pub fn unsupported(&self) -> bool {
        self.ie_major.is_some_and(|v| v < 7)
    }
}

#[cfg(test)]
pub(crate) const EDGE: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36 Edg/141.0.0.0";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_definitions() {
        let b = Browser::from_user_agent;
        assert_eq!(b(EDGE), Browser { uplevel: true, chrome: true, ..Browser::default() });
        assert_eq!(b("Mozilla/5.0 (X11; Linux x86_64; rv:143.0) Gecko/20100101 Firefox/143.0"), Browser { uplevel: true, firefox: true, ..Browser::default() });
        assert_eq!(b("Mozilla/5.0 (Macintosh) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15"), Browser { uplevel: true, safari: true, ..Browser::default() });
        assert_eq!(b("Mozilla/4.0 (compatible; MSIE 6.0; Windows NT 5.1)").ie_major, Some(6));
        assert!(b("Mozilla/4.0 (compatible; MSIE 6.0; Windows NT 5.1)").unsupported());
        assert!(b("Mozilla/5.0 (Windows NT 10.0; Trident/7.0; rv:11.0) like Gecko").is_ie());
        assert!(b("Opera/9.80 (Windows NT 6.0) Presto/2.12.388 Version/12.14").uplevel);
        for (ua, ie) in [("Mozilla/5.0 (Windows NT 10.0; Trident/7.0; .NET4.0C; rv:11.0) like Gecko", true), ("Mozilla/5.0 (Trident/10; rv:11.0)", true)] {
            assert_eq!(internet_explorer(ua), ie, "{ua}");
        }
        for ua in ["Mozilla/5.0 (Trident/6.0; rv:11.0)", "Mozilla/5.0 (Trident/7.0 rv:11.0)", "Mozilla/5.0 (Trident/7.0; xrv:11.0)", "Mozilla/5.0 (Trident/7.0; rv:11)"] {
            assert!(!internet_explorer(ua), "{ua}");
        }
        for ua in ["", "curl/8.5.0", "mozilla/5.0", "MSIE 6.0", "Generic Downlevel", "Opera/9", "Frobnicator 1.0"] {
            assert!(!b(ua).uplevel, "{ua}");
        }
    }
}
