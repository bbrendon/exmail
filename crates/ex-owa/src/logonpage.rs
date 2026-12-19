//! `/owa/auth/logon.aspx` and `/owa/auth/logoff.aspx` rendered from the Exchange pages of the client directory.
//!
//! Exchange serves these two pages from the front end (`FrontEnd\HttpProxy\owa\auth`, page classes
//! `Microsoft.Exchange.HttpProxy.Logon` / `Logoff` on `OwaPage`). The administrator copies that folder next to the other
//! client files: `<client_dir>/auth/logon.aspx`, `logoff.aspx` and `auth/<version>/{themes/resources,scripts/premium}`.
//! The pages are evaluated by [`crate::template`]; this module is the page class: the values the template asks for and
//! the `OwaPage` helpers (`InlineCss`, `InlineImage`, `InlineJavascript`, the `<!DOCTYPE>`/`OwaPage =` preamble).
//!
//! Only the English texts of `Microsoft.Exchange.Clients.Strings` are known to exmail (the page is rendered in `en-US`
//! whatever `Accept-Language` says), and the OWA virtual directory settings are the defaults: `LogonFormat` FullDomain,
//! no private/public computer choice, no light-version choice.

use crate::template::{Page, Template, Val};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Logon,
    Logoff,
}

/// What the page class reads from the request.
pub struct Context {
    pub kind: Kind,
    /// `<client_dir>`.
    pub client_dir: PathBuf,
    /// `Request.Url.Scheme`, and the host as `Request.Url.Host` plus the port when it is not the default one.
    pub scheme: String,
    pub host: String,
    pub query: Vec<(String, String)>,
    pub user_agent: String,
    pub cookie_pal: Option<String>,
    pub cookie_layout: Option<String>,
}

/// The `auth` folder of the client directory when it has the page `name` (Windows file names are case insensitive).
fn open_ci(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.exists() {
        return Some(direct);
    }
    std::fs::read_dir(dir).ok()?.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name)).map(|e| e.path())
}

/// `ProxyApplication.ApplicationVersion`: the version folder below `auth` (`15.2.2562`).
fn application_version(auth: &Path) -> Option<String> {
    let mut best: Option<(Vec<u64>, String)> = None;
    for e in std::fs::read_dir(auth).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let parts: Option<Vec<u64>> = name.split('.').map(|p| p.parse().ok()).collect();
        if let Some(p) = parts.filter(|p| p.len() >= 3 && e.path().is_dir())
            && best.as_ref().is_none_or(|(b, _)| p > *b)
        {
            best = Some((p, name));
        }
    }
    best.map(|(_, n)| n)
}

/// Whether the client directory has the page `kind` (otherwise exmail's own plain form is served).
pub fn available(client_dir: &Path, kind: Kind) -> bool {
    let auth = client_dir.join("auth");
    let file = if kind == Kind::Logon { "logon.aspx" } else { "logoff.aspx" };
    open_ci(&auth, file).is_some_and(|p| p.is_file()) && application_version(&auth).is_some()
}

/// Renders the page. `Err`: the template needs something this page class does not provide (the page is then not served
/// rather than served wrong).
pub fn render(ctx: Context) -> Result<String, String> {
    let auth = ctx.client_dir.join("auth");
    let file = if ctx.kind == Kind::Logon { "logon.aspx" } else { "logoff.aspx" };
    let path = open_ci(&auth, file).ok_or("no page template")?;
    let src = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let src = src.strip_prefix('\u{feff}').unwrap_or(&src);
    let version = application_version(&auth).ok_or("no version folder below auth")?;
    let t = Template::parse(src)?;
    let page = AuthPage { ctx, auth, version };
    let body = t.render(&page)?;
    // `OwaPage.OnPreRender`: the DOCTYPE (`UseStrictMode` is false for both pages) and the page class.
    let class = if page.ctx.kind == Kind::Logon { "ASP.auth_logon_aspx" } else { "ASP.auth_logoff_aspx" };
    Ok(format!(
        "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\">\n<!-- OwaPage = {class} -->\n{body}"
    ))
}

struct AuthPage {
    ctx: Context,
    auth: PathBuf,
    version: String,
}

// ---------------------------------------------------------------------------------------------- strings

/// `Microsoft.Exchange.Clients.Strings` (en-US) of the two pages.
fn string(id: &str) -> Option<&'static str> {
    Some(match id {
        "OutlookWebAccess" => "Outlook",
        "SignInHeader" => "Outlook",
        "EACSignInHeader" => "Exchange Admin Center",
        "EmailAddressColon" => "Email address:",
        "UserNameColon" => "User name:",
        "DomainSlashUserNameColon" => "Domain\\user name:",
        "UserNamePlaceholder" => "user name",
        "EmailAddressPlaceholder" => "email address",
        "DomainUserNamePlaceholder" => "domain\\\\user name",
        "EnterPassword" => "password",
        "PasswordColon" => "Password:",
        "ShowPassword" => "Show password",
        "ThisIsAPrivateComputer" => "Private computer",
        "OpenParentheses" => "(",
        "CloseParentheses" => ")",
        "ShowExplanation" => "What is this?",
        "HideExplanation" => "Hide explanation",
        "PrivateExplanation" => "Select this option if you're the only person who uses this computer. Your server will allow a longer period of inactivity before signing you out.",
        "PrivateWarning" => "Warning:  By selecting this option, you confirm that this computer complies with your organization's security policy.",
        "BasicExplanationLink" => "click here.",
        "BasicExplanation" => "The light version of Outlook on the web includes fewer features. Use it if you're on a slow connection or using a computer with unusually strict browser security settings. We also support the full Outlook experience on some browsers on Windows, Mac, and Linux computers. To see all the supported browsers and operating systems, {0}",
        "UseOutlookWebAccessBasicClient" => "Use the light version",
        "InvalidCredentialsMessage" => "The user name or password you entered isn't correct. Try entering it again.",
        "LogoffMessage" => "You've successfully signed out of Outlook. Please close all browser windows.",
        "TimeoutMessage" => "Your session has timed out. To protect your account from unauthorized access, the connection to your mailbox is closed after a period of inactivity. Please re-enter your user name and password.",
        "LogoffChangePasswordMessage" => "Your password has been changed. You can now sign in with your new password.",
        "LogOn" => "sign in",
        "Retry" => "retry",
        "CookiesDisabledMessage" => "Please enable cookies for this Web site.{0}Cookies are currently disabled by your browser. Outlook requires that cookies be enabled. {0}For information about how to enable cookies, see the Help for your Web browser.",
        "NoScriptMessage" => "To use Outlook, browser settings must allow scripts to run. For information about how to allow scripts, consult the Help for your browser. If your browser doesn't support scripts, you can download {0}Windows Internet Explorer{1} for access to Outlook.",
        "LogoffWindowTitle" => "Outlook - Sign out",
        "LogoffWarning" => "You have successfully signed out of Outlook. To help protect your e-mail account, close all browser windows.",
        "LogoffChangePasswordDownlevel" => "Your password has been changed. We recommend that you close all browser windows at this time.",
        "LogoffChangePasswordClickOkToLogin" => "Your password has been changed. Click OK to sign in with your new password.",
        "OK" => "OK",
        "LogoffCloseHelpText" => "Click here to close the window.",
        "LogoffClose" => "Close Window",
        "ConnectedToExchange" => "Connected to Microsoft Exchange",
        _ => return None,
    })
}

/// `EncodingUtilities.HtmlEncode` (AntiXssEncoder): `& < > " '`.
fn html_encode(s: &str) -> String {
    crate::html_escape(s)
}

/// `EncodingUtilities.JavascriptEncode`.
fn javascript_encode(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '!' | '"' | '\'' | '/' | '<' | '>' | '\\' => {
                o.push('\\');
                o.push(c);
            }
            '\r' => o.push_str("\\r"),
            '\n' => o.push_str("\\n"),
            c => o.push(c),
        }
    }
    o
}

/// `HttpUtility.UrlEncode`: letters, digits and `-_.!*()` stay, a space is `+`, everything else is `%xx` (lower case).
fn url_encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'*' | b'(' | b')' => o.push(b as char),
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{b:02x}")),
        }
    }
    o
}

/// `string.Format` with `{0}`, `{1}` placeholders (`{{` and `}}` are braces).
fn format_args(fmt: &str, args: &[Val]) -> String {
    let c: Vec<char> = fmt.chars().collect();
    let mut o = String::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '{' if c.get(i + 1) == Some(&'{') => {
                o.push('{');
                i += 2;
            }
            '}' if c.get(i + 1) == Some(&'}') => {
                o.push('}');
                i += 2;
            }
            '{' => {
                let end = c[i..].iter().position(|x| *x == '}').map(|e| e + i);
                let idx = end.and_then(|e| c[i + 1..e].iter().collect::<String>().parse::<usize>().ok());
                match (end, idx.and_then(|n| args.get(n))) {
                    (Some(e), Some(a)) => {
                        o.push_str(&a.text());
                        i = e + 1;
                    }
                    _ => {
                        o.push('{');
                        i += 1;
                    }
                }
            }
            ch => {
                o.push(ch);
                i += 1;
            }
        }
    }
    o
}

// ---------------------------------------------------------------------------------------------- the request

/// `UserAgentParser.Parse`: the application, its major version and the platform.
fn parse_user_agent(ua: &str) -> (&'static str, i32, &'static str) {
    if ua.is_empty() {
        return ("", 0, "");
    }
    let lower = ua.to_ascii_lowercase();
    let find = |n: &str| lower.find(&n.to_ascii_lowercase());
    let mut app = "";
    let mut pos = 0;
    for a in ["Opera", "Netscape", "MSIE", "Safari", "Firefox", "Chrome", "rv:"] {
        let Some(p) = find(a) else { continue };
        if a == "Safari" && find("Chrome").is_some() {
            continue;
        }
        if a == "rv:" && find("Trident").is_none() {
            continue;
        }
        app = a;
        pos = p;
        break;
    }
    if app.is_empty() {
        return ("", 0, "");
    }
    let start = match app {
        "MSIE" | "Firefox" | "Chrome" => pos + app.len() + 1,
        // `userAgent.IndexOf("Version/") + 8`: -1 + 8 when it is missing.
        "Safari" => ua.find("Version/").map_or(7, |p| p + 8),
        "rv:" => pos + app.len(),
        _ => return (app_static(app), 0, ""),
    };
    let b = ua.as_bytes();
    let mut end = start;
    while end < b.len() && (b[end].is_ascii_digit() || b[end] == b'.') {
        end += 1;
    }
    if end == start || start > b.len() {
        return (app_static(app), 0, "");
    }
    // `new UserAgentVersion(text)`: up to three numbers; a bad one makes the version (and the platform) unknown.
    let mut first: Option<i32> = None;
    for (n, part) in ua[start..end].split('.').take(3).enumerate() {
        match part.parse::<i32>() {
            Ok(v) => {
                if n == 0 {
                    first = Some(v);
                }
            }
            Err(_) => return (app_static(app), 0, ""),
        }
    }
    let platform = ["Windows NT", "Windows 98; Win 9x 4.90", "Windows 2000", "Macintosh", "Linux"].into_iter().find(|p| find(p).is_some()).unwrap_or("");
    (app_static(app), first.unwrap_or(0), platform)
}

fn app_static(a: &str) -> &'static str {
    ["Opera", "Netscape", "MSIE", "Safari", "Firefox", "Chrome", "rv:"].into_iter().find(|x| *x == a).unwrap_or("")
}

/// `Extensions.IsDownLevelClient`: everything but a recent IE/Chrome/Firefox/Safari on a desktop is down level.
fn is_down_level(ua: &str) -> bool {
    let (app, build, platform) = parse_user_agent(ua);
    let lower = ua.to_ascii_lowercase();
    let windows = platform == "Windows NT" || platform == "Windows 98; Win 9x 4.90" || platform == "Windows 2000";
    // MSIEBrowserMinPremiumVersion (ClientsCommon.settings.ini).
    let modern = (app == "rv:" && build >= 11 && platform == "Windows NT")
        || (app == "MSIE" && build >= 10 && windows)
        || (app == "Safari" && ((build >= 3 && platform == "Macintosh") || (platform == "Linux" && lower.contains("qtcarbrowser"))))
        || (app == "Firefox"
            && ((build >= 3 && (windows || platform == "Macintosh" || platform == "Linux")) || (build >= 41 && platform == "Android" && lower.contains("mobi"))))
        || (app == "Chrome" && build >= 1 && (platform == "Windows NT" || platform == "Macintosh"));
    !modern
}

/// `UserAgent.Layout` (`Layout` cookie, else the device) with the `layout` of the query or of the `url` overriding it.
fn layout(ctx: &Context) -> &'static str {
    let from_str = |s: &str| match s.to_lowercase().as_str() {
        "mouse" => Some("mouse"),
        "twide" | "touchwide" => Some("twide"),
        "tnarrow" | "touchnarrow" => Some("tnarrow"),
        _ => None,
    };
    let q = |n: &str| ctx.query.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str());
    let explicit = match q("layout") {
        Some(l) => from_str(l),
        None => q("url").and_then(|u| {
            let i = u.find('?').filter(|i| *i + 1 < u.len())?;
            form_urlencoded::parse(&u.as_bytes()[i + 1..]).find(|(k, _)| k == "layout").and_then(|(_, v)| from_str(&v))
        }),
    };
    if let Some(l) = explicit {
        return l;
    }
    if let Some(c) = ctx.cookie_layout.as_deref() {
        match c {
            "Mouse" => return "mouse",
            "TouchWide" => return "twide",
            "TouchNarrow" => return "tnarrow",
            _ => {}
        }
    }
    let ua = ctx.user_agent.to_lowercase();
    if ua.contains("ipad") || (ua.contains("android") && !ua.contains("mobile")) {
        "twide"
    } else if ["iphone", "android", "mobile", "mowa", "phone"].iter().any(|k| ua.contains(k)) {
        "tnarrow"
    } else {
        "mouse"
    }
}

/// `Utilities.GetBrowserType`.
fn browser_type(ua: &str) -> &'static str {
    match parse_user_agent(ua).0 {
        "MSIE" => "IE",
        "Opera" => "Opera",
        "Safari" => "Safari",
        "Firefox" => "Firefox",
        "Chrome" => "Chrome",
        _ => "Other",
    }
}

/// `UrlUtilities.IsEcpUrl`.
fn is_ecp_url(u: &str) -> bool {
    if u.is_empty() {
        return false;
    }
    let ci = |s: &str, p: &str| s.len() >= p.len() && s.is_char_boundary(p.len()) && s[..p.len()].eq_ignore_ascii_case(p);
    if u.eq_ignore_ascii_case("/ecp") || ci(u, "/ecp/") {
        return true;
    }
    let Some((_, rest)) = u.split_once("://") else { return false };
    let path = rest.find(['/', '?', '#']).map_or("", |i| &rest[i..]);
    let path = path.split(['?', '#']).next().unwrap_or("");
    path.eq_ignore_ascii_case("/ecp") || ci(path, "/ecp/")
}

/// `UrlUtilities.IsEacUrl`.
fn is_eac_url(u: &str) -> bool {
    if !is_ecp_url(u) {
        return false;
    }
    match u.find('?').filter(|i| *i > 0) {
        Some(i) => {
            let parts: Vec<&str> = u[i + 1..].split('&').collect();
            !parts.contains(&"rfr=owa") && !parts.contains(&"rfr=olk")
        }
        None => true,
    }
}

/// `ThemeFileList.GetNameFromId`.
fn theme_file(id: &str) -> Option<&'static str> {
    Some(match id {
        "LogonCss" => "logon.css",
        "OutlookLogoWhite" => "olk_logo_white.png",
        "OutlookLogoWhiteSmall" => "olk_logo_white_small.png",
        "OwaHeaderTextBlue" => "owa_text_blue.png",
        "BackgroundGradientLogin" => "bg_gradient_login.png",
        "SignInArrow" => "Sign_in_arrow.png",
        "SignInArrowRtl" => "Sign_in_arrow_rtl.png",
        "Error" => "warn.png",
        "LogonTopLeft" => "lgntopl.gif",
        "LogonTopRight" => "lgntopr.gif",
        "LogonBottomLeft" => "lgnbotl.gif",
        "LogonBottomRight" => "lgnbotr.gif",
        "LogonExchangeLogo" => "lgnexlogo.gif",
        "FavoriteIcon" => "favicon.ico",
        _ => return None,
    })
}

fn mime(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("ico") => "image/x-icon",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

/// `File.ReadAllText`: UTF-8, a byte order mark dropped.
fn read_text(p: &Path) -> Option<String> {
    let t = std::fs::read_to_string(p).ok()?;
    Some(t.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(t))
}

impl AuthPage {
    fn q(&self, name: &str) -> Option<&str> {
        self.ctx.query.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    fn authority(&self) -> String {
        let h = self.ctx.host.strip_suffix(":443").filter(|_| self.ctx.scheme == "https").unwrap_or(&self.ctx.host);
        h.to_owned()
    }
    fn reason(&self) -> &'static str {
        match self.q("reason") {
            Some("1") => "Logoff",
            Some("2") => "InvalidCredentials",
            Some("3") => "Timeout",
            Some("4") => "ChangePasswordLogoff",
            _ => "None",
        }
    }
    fn is_down_level(&self) -> bool {
        is_down_level(&self.ctx.user_agent)
    }
    fn replace_current(&self) -> bool {
        self.q("replaceCurrent") == Some("1") || self.is_down_level()
    }
    /// `Logon.LogoffUrl`.
    fn logoff_url(&self) -> String {
        format!("{}://{}/owa/logoff.owa", self.ctx.scheme, self.authority())
    }
    /// `Logon.Destination`: the `url` parameter, or `Request.GetBaseUrl()` (the application root without the slash).
    fn destination(&self) -> String {
        match self.q("url") {
            Some(u) if !u.eq_ignore_ascii_case(&self.logoff_url()) => u.to_owned(),
            _ => format!("{}://{}/owa", self.ctx.scheme, self.authority()),
        }
    }
    /// `Logon.CloseWindowUrl`.
    fn close_window_url(&self) -> String {
        let d = self.destination();
        if let Some((_, rest)) = d.split_once("://") {
            let path = rest.find(['/', '?', '#']).map_or("", |i| &rest[i..]);
            let path = path.split(['?', '#']).next().unwrap_or("");
            if path.to_ascii_lowercase().ends_with("/closewindow.aspx") {
                return d;
            }
        }
        format!("{}://{}/owa/?ae=Dialog&t=CloseWindow&exsvurl=1", self.ctx.scheme, self.authority())
    }
    fn ecp(&self) -> bool {
        is_eac_url(&self.destination())
    }
    /// `OwaPage.IsPalEnabled`.
    fn pal_enabled(&self) -> bool {
        if let Some(c) = &self.ctx.cookie_pal {
            return c != "-1";
        }
        self.q("palenabled") == Some("1") || self.ctx.user_agent.contains("MSAppHost")
    }
    fn auth_resource(&self, partial: &str, name: &str) -> Option<PathBuf> {
        let dir = open_ci(&self.auth, &self.version)?;
        let mut d = dir;
        for seg in partial.split('/') {
            d = open_ci(&d, seg)?;
        }
        open_ci(&d, name)
    }
    /// `OwaPage.InlineCss`: the style sheet as a `<style>` element.
    fn inline_css(&self, file: &str) -> Result<String, String> {
        let p = self.auth_resource("themes/resources", file).ok_or_else(|| format!("missing style sheet {file}"))?;
        Ok(format!("<style>{}</style>", read_text(&p).ok_or("unreadable style sheet")?))
    }
    /// `OwaPage.InlineJavascript`.
    fn inline_javascript(&self, file: &str) -> Result<String, String> {
        let p = self.auth_resource("scripts/premium", file).ok_or_else(|| format!("missing script {file}"))?;
        Ok(format!("<script>{}</script>", read_text(&p).ok_or("unreadable script")?))
    }
    /// `OwaPage.InlineImage`: a data URI.
    fn inline_image(&self, file: &str) -> Result<String, String> {
        use base64::Engine;
        let p = self.auth_resource("themes/resources", file).ok_or_else(|| format!("missing image {file}"))?;
        let data = std::fs::read(p).map_err(|e| e.to_string())?;
        Ok(format!("data:{};base64,{}", mime(file), base64::engine::general_purpose::STANDARD.encode(data)))
    }
    /// `Logoff.Message`.
    fn logoff_message(&self) -> String {
        let id = if self.q("ChgPwd") == Some("1") {
            if self.is_down_level() { "LogoffChangePasswordDownlevel" } else { "LogoffChangePasswordClickOkToLogin" }
        } else {
            "LogoffWarning"
        };
        html_encode(string(id).unwrap_or_default())
    }
}

fn s(v: impl Into<String>) -> Option<Val> {
    Some(Val::Str(v.into()))
}

impl Page for AuthPage {
    fn value(&self, path: &str) -> Option<Val> {
        let path = path.strip_prefix("this.").unwrap_or(path);
        if let Some(id) = path.strip_prefix("Strings.IDs.") {
            return string(id).map(|_| Val::Str(id.to_owned()));
        }
        if let Some(id) = path.strip_prefix("ThemeFileId.") {
            return theme_file(id).map(|_| Val::Str(id.to_owned()));
        }
        if let Some(r) = path.strip_prefix("LogonReason.") {
            return s(r);
        }
        if let Some(r) = path.strip_prefix("LogoffReason.") {
            return s(r);
        }
        if let Some(r) = path.strip_prefix("BrowserType.") {
            return s(r);
        }
        let b = |v: bool| Some(Val::Bool(v));
        match path {
            "OwaUrl.AuthFolder.ImplicitUrl" => s("/owa/auth/"),
            "ProxyApplication.ApplicationVersion" => s(self.version.clone()),
            "PageTitle" => s(html_encode(string(if self.ecp() { "EACSignInHeader" } else { "OutlookWebAccess" })?)),
            "SignInHeader" => s(html_encode(string(if self.ecp() { "EACSignInHeader" } else { "SignInHeader" })?)),
            "IsEcpDestination" => b(self.ecp()),
            // `LogonFormat` FullDomain: `Domain\\user name:`.
            "UserNameLabel" => s(html_encode(string("DomainSlashUserNameColon")?)),
            "UserNamePlaceholder" => s(string("DomainUserNamePlaceholder")?),
            "ReplaceCurrent" => b(self.replace_current()),
            "IsDownLevelClient" => b(self.is_down_level()),
            "Reason" => s(self.reason()),
            "Destination" => s(self.destination()),
            "CloseWindowUrl" => s(self.close_window_url()),
            "ShowOwaLightOption" | "ShowPublicPrivateSelection" | "IsRtl" | "SMimeEnabledPerServer" => b(false),
            "UserAgent.LayoutString" => s(layout(&self.ctx)),
            "LoadFailedCookieName" => s("loadFailed"),
            "LoadFailedMessageValue" => s("logon page loaded"),
            "OwaPage.SupportedBrowserHelpUrl" => s("http://office.com/redir/HA102824601.aspx"),
            "Message" => s(self.logoff_message()),
            "Context" | "Response.Output" => Some(Val::Null),
            "Request.UserAgent" => s(self.ctx.user_agent.clone()),
            _ => None,
        }
    }

    fn call(&self, name: &str, args: &[Val]) -> Option<Val> {
        let a0 = args.first().map(Val::text).unwrap_or_default();
        match name {
            "LocalizedStrings.GetHtmlEncoded" => s(html_encode(string(&a0)?)),
            "Strings.GetLocalizedString" => s(string(&a0)?),
            "InlineCss" => {
                let file = theme_file(&a0).map(str::to_owned).unwrap_or(a0);
                s(self.inline_css(&file).ok()?)
            }
            "InlineJavascript" => s(self.inline_javascript(&a0).ok()?),
            "InlineImage" => s(self.inline_image(theme_file(&a0)?).ok()?),
            // `Culture.GetCssFontFileNameFromCulture(en-US)`.
            "GetDefaultCultureCssFontFileName" => s("owafont.css"),
            "GetNoScriptHtml" => {
                let fmt = html_encode(string("NoScriptMessage")?);
                s(format_args(&fmt, &[Val::Str("<a href=\"https://go.microsoft.com/fwlink/?linkid=2009667&clcid=0x409\">".into()), Val::Str("</a>".into())]))
            }
            "EncodingUtilities.JavascriptEncode" => s(javascript_encode(&a0)),
            "EncodingUtilities.HtmlEncode" => s(html_encode(&a0)),
            "HttpUtility.UrlEncode" => s(url_encode(&a0)),
            "string.Format" | "String.Format" => s(format_args(&a0, args.get(1..).unwrap_or(&[]))),
            "IsPalEnabled" => Some(Val::Bool(self.pal_enabled())),
            "ThemeManager.RenderBaseThemeFileUrl" => {
                // `RenderThemeFileUrl`: `<version>/themes/resources/<file>` (the page writes the `/owa/auth/` before it).
                let id = args.get(1)?.text();
                s(format!("{}/themes/resources/{}", self.version, theme_file(&id)?))
            }
            "Utilities.GetBrowserType" => s(browser_type(&a0)),
            _ => None,
        }
    }

    fn statement(&self, name: &str, out: &mut String) -> bool {
        match name {
            // `Logon.RenderLogonHref`.
            "RenderLogonHref" => {
                out.push_str("logon.aspx?replaceCurrent=1");
                let reason = self.reason();
                if reason != "None" {
                    out.push_str("&reason=");
                    out.push_str(match reason {
                        "Logoff" => "1",
                        "InvalidCredentials" => "2",
                        "Timeout" => "3",
                        _ => "4",
                    });
                }
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

    #[test]
    fn down_level_clients_are_decided_like_exchange() {
        assert!(!is_down_level(CHROME));
        assert!(is_down_level("curl/8.5.0"));
        assert!(is_down_level(""));
        assert!(is_down_level("Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1"));
        assert!(!is_down_level("Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:121.0) Gecko/20100101 Firefox/121.0"));
        assert!(!is_down_level("Mozilla/5.0 (Windows NT 10.0; WOW64; Trident/7.0; rv:11.0) like Gecko"));
        assert!(is_down_level("Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Mobile Safari/537.36"));
    }

    #[test]
    fn encoders_match_the_lab() {
        assert_eq!(javascript_encode(&url_encode("a b'c!(x)~")), "a+b%27c\\!(x)%7e");
        assert_eq!(url_encode("https://h/owa/"), "https%3a%2f%2fh%2fowa%2f");
        assert_eq!(format_args("a {0} b {1} {{c}}", &[Val::Str("x".into()), Val::Str("y".into())]), "a x b y {c}");
    }

    #[test]
    fn ecp_destinations() {
        assert!(is_eac_url("/ecp/"));
        assert!(is_eac_url("https://h/ecp/default.aspx"));
        assert!(!is_eac_url("https://h/ecp/?rfr=owa"));
        assert!(!is_eac_url("https://h/owa/"));
    }
}
