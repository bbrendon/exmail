//! `error.aspx?cause=<x>`: the page the control panel shows for a failed request.
//!
//! The markup is exmail's own rendering of that page: the same bytes the lab answers (tests compare them with
//! `analysis/live/ecp/bodies/e-*.html`), without Microsoft's copyright comment.

use crate::webforms::browser::Browser;
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};

/// The build folder every page links to (`ThemeResource.GetThemeResource`).
pub const BUILD: &str = "15.2.2562.57";

/// (cause, status, page title, message title as written in the HTML, message text as written in the HTML, cause marker).
const CAUSES: &[(&str, u16, &str, &str, &str, &str)] = &[
    ("noroles", 403, "Sign Out", "Sorry! Access denied :(", "You don't have permission to open this page. If you're a new user or were recently assigned credentials, please wait 15 minutes and try again.", "{0625DA3C-35EC-4027-8905-B924F3B8764B}"),
    ("noplans", 403, "Sign Out", "Sorry! Access denied :(", "Your organization does not have proper service plan to open this page. Please check with Microsoft Support Engineer to get service plan information and try again.", "{A8ED35E6-0811-4384-B631-E72D92675172}"),
    ("noflights", 403, "Sign Out", "Sorry! Access denied :(", "Your organization has not been enabled for the feature exposed by this page, please check with microsoft Support Engineer to request the permission and try again.", "{5BD702EC-DE4B-4A41-9F16-10E7F3B6421F}"),
    ("lowversion", 403, "Outlook Web App - Sign Out", "Page Not Found :(", "Your mailbox can't be accessed using the address you entered. To obtain the correct address, please contact your email admin.", "{C7B61A13-1F89-4511-B103-69B9CD9F72FC}"),
    ("nonmailbox", 403, "Outlook - Sign Out", "Access Denied :(", "You have to be signed in to your account to open this page. If you don't have an account on this Microsoft service, please contact your email admin.", "{FEE4FCBB-25E7-4e14-95CA-015FE48F44F1}"),
    ("nonuniquerecipient", 403, "Outlook", "Multiple Mailboxes Found :(", "More than one mailbox has the same email address. To resolve this issue, contact your administrator.", "{A9E5C855-51A7-434c-A166-B95C36C51DF1}"),
    ("nocookies", 412, "Sign Out", "Cookies Are Disabled :(", "To use this service, you have to enable cookies in your Web browser settings. For information about how to enable cookies, see Help for your Web browser.", "{6741ACE8-BCD8-44f0-A347-F83FF2AF7BAB}"),
    ("noscripts", 412, "Sign Out", "Scripting is disabled :(", "To use this service, your Web browser settings must allow scripts to run. For information about how to allow scripts, see Help for your Web browser. If your Web browser doesn't support scripts, you can download <a href=\"https://go.microsoft.com/fwlink/?linkid=2009667&clcid=0x409\">Microsoft Internet Explorer</a>.", "{F4B5916E-2918-4ccf-BA70-BDA87086AC67}"),
    ("badrequest", 400, "Outlook", "Bad Request :(", "The request sent by your browser was not valid.", "{DBF4E0B7-A1A5-4612-8DE0-13765ACC1C32}"),
    ("badqueryparameter", 400, "Outlook", "Missing or invalid query parameter :(", "The request sent by your browser has a missing or invalid query parameter.", "{AA3FDA36-21E8-42C4-A0F2-97AF7B8EDC5D}"),
    ("urlnotfound", 404, "Outlook", "Page Not Found :(", "The specified page couldn't be found.", "{F20FE81B-89F2-4ef1-8FDC-8F522EDBD9F9}"),
    ("urlnotfoundornoaccess", 403, "Outlook", "Sorry! Access denied :(", "The page may not be available or you might not have permission to open the page. Please contact your administrator for the required credentials. For new credentials to take effect, you have to close this window and log on again.", "{10D85825-CE48-47f9-9DD2-34DE9992DB8E}"),
    ("browsernotsupported", 412, "Outlook", "Unsupported Browser :(", "This service is currently supported on Windows Internet Explorer 7 and later versions, Mozilla Firefox 3.0 and later versions, Apple Safari 3.0 and later versions, and Google Chrome 1.0 and later versions. <a href=\"http://technet.microsoft.com/en-US/library/ms.exch.eac.BrowserNotSupportedHelp(EXCHG.150).aspx?v=15.2.2562.57&l=0\">Learn more</a> about which browser and operating system combinations support the complete set of features.", "{AEA05820-5619-4f79-A5A1-69B43AF6FAEC}"),
    ("messagenotfound", 500, "Message doesn't exist", "The message doesn&#39;t exist :(", "The selected message doesn't exist. ", "{31F23924-7106-4132-8CF2-F0E094CE5DD2}"),
    ("owalogin", 412, "Outlook", "Page Not Found :(", "You need to sign in to Outlook Web App before you access this page.", "{D3A51030-A690-4b8a-98A9-705924DFA0AB}"),
    ("owapremium", 412, "Outlook", "This feature isn&#39;t supported in the light version of Outlook on the web. :(", "This feature isn't supported if Outlook Web App is set to maximize the blind or low vision experience.", "{F9246DFC-11C2-4e53-AB25-496D5FB84AAF}"),
    ("overbudget", 503, "Outlook", "Server Is Busy :(", "The service is busy. Please try again in a few minutes.", "{E3D04400-2050-49b1-A85B-775581BC35F9}"),
    ("upgrading", 500, "Outlook", "We&#39;re Upgrading Your Mailbox :(", "This feature is temporarily unavailable, but it will be back soon. In the meantime, other features are up and running as usual.", "{83D84498-82C7-46cd-841F-81638E0C606F}"),
    ("transientserviceerror", 500, "Outlook", "Service Is Unavailable :(", "The service is temporarily unavailable. Please try again in a few minutes.", "{BAECCE0F-A1F7-4396-B834-FA3F63A06DFB}"),
    ("proxy", 404, "Outlook", "Invalid Service Address :(", "This service can't be accessed using the given address. Please contact your email admin to get the correct address.", "{AB2947B3-AFB9-4365-BD31-89284BC68EB0}"),
    ("noeso", 500, "Outlook", "Mailbox Has Not Been Upgraded :(", "Your organization is being upgraded to a newer version of the service. This mailbox hasn't been upgraded yet, so you can't access it using Manage Another User.", "{5C100BC7-4975-4fb9-89F6-F3082B70B647}"),
    ("regionalsettingsnotconfigured", 412, "Outlook", "Regional settings aren&#39;t configured. :(", "Please sign in to Outlook Web App and select a language and a time zone.", "{88BE340C-10B5-4B6E-9EF6-702A30198293}"),
    ("anonymousauthenticationdisabled", 500, "Outlook", "IIS Authentication Configuration Error :(", "Anonymous authentication for the Exchange Administration Center has been turned off. Please contact your administrator.", "{63668E51-23A5-4F34-B950-1607F42280B0}"),
    ("cannotaccessoptionswithbeparamorcookie", 400, "Outlook", "Outlook Web App Options :(", "There was a problem opening Options in Outlook Web App. Please click Sign out below, then sign in to Options in Outlook Web App again. If that doesn't work, sign out, delete browser cookies, and sign in again.", "{B8F74463-3AA4-403E-BD77-C572962E49E0}"),
    ("unexpected", 500, "Outlook", "Unexpected Error :(", "An error occurred and your request couldn't be completed. Please try again.", "{219108EE-434F-4fe1-BBD0-1394ECC1F9D0}"),
];

/// `ErrorPageContents.GetContentsForErrorType`: case-insensitive, anything unknown is `unexpected`.
fn contents(cause: &str) -> &'static (&'static str, u16, &'static str, &'static str, &'static str, &'static str) {
    let lower = cause.to_ascii_lowercase();
    CAUSES.iter().find(|c| c.0 == lower).unwrap_or_else(|| CAUSES.last().expect("the table ends with `unexpected`"))
}

/// The page for `cause` (the raw query value; `None` = no `cause` parameter, which Exchange treats as `unexpected`).
/// `transferred` is true when the request was moved here from another page (`Server.Transfer`): those answers carry
/// `X-Frame-Options` and `X-ECP-ERROR` (`exception` names the .NET exception type).
pub fn page(cause: Option<&str>, transferred: bool, exception: Option<&str>) -> Response {
    page_for(cause, transferred, exception, Browser::default())
}

/// `ErrorPage.OnPreRender`: the `nocookies` text of `IsBrowser("IE")` (`CookiesDisabledMessageForIE`, as the lab writes it).
const NO_COOKIES_IE: &str = "Please make sure that you enabled cookies in your browser settings and that your Exchange Admininstration Center domain has been added to trusted sites or local intranet zones. <a target=\"Help\" href=\"http://technet.microsoft.com/en-US/library/ms.exch.eac.CookiesDisabledMessageForIE(EXCHG.150).aspx?v=15.2.2562.57&l=0\">Learn more</a>";

/// `page` for the request's browser. `EncodingLabel.OnInit` adds `aria-hidden` to every label for Internet Explorer
/// (`Util.IsIE`); the `nocookies` text differs only for `IsBrowser("IE")`, which Internet Explorer 11 is not.
pub fn page_for(cause: Option<&str>, transferred: bool, exception: Option<&str>, browser: Browser) -> Response {
    let raw = cause.unwrap_or("unexpected");
    let (_, status, title, msg_title, msg, marker) = contents(raw);
    // `ErrorPage.OnPreRender` compares the raw value (case-sensitive) for the sign-out controls.
    let (hint, link, vdir) = match raw {
        "noroles" => (true, true, "/ecp/"),
        "cannotaccessoptionswithbeparamorcookie" => (false, true, "/owa/"),
        _ => (false, false, ""),
    };
    let msg = if raw == "nocookies" && browser.ie_major.is_some() { NO_COOKIES_IE } else { msg };
    let ws = "                    \n";
    let mut body = HEAD.replace("@TITLE@", title).replace("@CODE@", &status.to_string()).replace("@MSGTITLE@", msg_title).replace("@MSG@", msg);
    body.push_str(ws);
    if hint {
        body.push_str(HINT);
        body.push_str(ws);
    }
    if link {
        body.push_str(BUTTON);
        body.push_str(ws);
    }
    body.push_str(&TAIL.replace("@MARKER@", marker).replace("@VDIR@", vdir));
    if browser.is_ie() {
        // the four labels of the markup: code, title, sign-out hint and the button's text
        for tag in ["<span id=\"msgCode\"", "<span id=\"msgTitle\"", "<span id=\"msgSignOut\"", "<span"] {
            let open = format!("{tag}>");
            body = body.replace(&open, &format!("{tag} aria-hidden=\"false\">"));
        }
    }
    let body = body.replace("@BUILD@", BUILD);
    // ASP.NET writes CRLF; the template above uses LF.
    let body = body.replace('\n', "\r\n");
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = StatusCode::from_u16(*status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private"));
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    if transferred {
        h.insert("X-Frame-Options", HeaderValue::from_static("SameOrigin"));
    }
    if let Some(e) = exception.and_then(|e| HeaderValue::from_str(e).ok()) {
        h.insert("X-ECP-ERROR", e);
    }
    r
}

const HEAD: &str = r#"

<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">
<!-- {6DD23A7E-5C94-4d52-B537-2EA53079B2D5} -->
<html xmlns="http://www.w3.org/1999/xhtml" dir="ltr" lang="en-US">

	<head id="Head1"><meta http-equiv="Content-Type" content="text/html;&#32;CHARSET=utf-8" /><meta content="MSHTML&#32;6.00.5730.11" name="GENERATOR" />
		<link rel="shortcut icon" href="/ecp/@BUILD@/themes/default/favicon.ico" type="image/x-icon" />
	<link href="/ecp/@BUILD@/themes/default/main_default.css" type="text/css" rel="stylesheet" /><title>
	@TITLE@
</title></head>

	<body scroll="no">
        <div class="errorMainDiv">
            <img class="&#32;CommonSprite&#32;OutlookLogo" title="Outlook" src="/ecp/@BUILD@/themes/default/clear1x1.gif" alt="Outlook" />

            <div class="errorMessageContainer">
                <div class="errorHeader"><span id="msgCode">@CODE@</span></div>
                <div class="errorSubHeader"><span id="msgTitle">@MSGTITLE@</span></div>
                <div class="errorDetails">
                    <div class="errorMsg">@MSG@</div>
"#;

const HINT: &str = r#"                        <div class="errorMsg"><span id="msgSignOut">You&#39;re still signed in. If you want to sign out, use the link below.</span></div>
"#;

const BUTTON: &str = r#"                        <button class="errorPageButton" onclick="signOut();">
                            <img class="&#32;CommonSprite&#32;B-CO" title="sign&#32;out" src="/ecp/@BUILD@/themes/default/clear1x1.gif" alt="sign&#32;out" />
                            <span>sign out</span>
                        </button>
"#;

const TAIL: &str = r#"                </div>

                <!-- cause:@MARKER@ -->
            </div>

            <div class="errorFooter">
                <img class="&#32;CommonSprite&#32;OfficeLogo" title="Office" src="/ecp/@BUILD@/themes/default/clear1x1.gif" alt="Office" />
            </div>
        </div>
        <script>
            function signOut() {
                var url =
                    window.location.protocol +
                    "//" +
                    window.location.hostname +
                    ((window.location.port == "") ? "" : ":" + window.location.port) +
                    "@VDIR@";

                window.location.href = "logoff.aspx?src=exch&url=" + url;
            }

            function showHideMoreInfo() {
                var moreInfo = document.getElementById("moreInfo");
                if (moreInfo.style.display == "none")
                    moreInfo.style.display = "block";
                else
                    moreInfo.style.display = "none";
            }
        </script>
	</body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    async fn text(r: Response) -> String {
        String::from_utf8(axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap()
    }

    /// Every cause renders the lab's bytes (`analysis/live/ecp/bodies`), with the right status.
    #[tokio::test]
    async fn pages_match_the_lab() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../analysis/live/ecp/bodies");
        for (cause, status, ..) in CAUSES {
            let want = std::fs::read(dir.join(format!("e-{cause}.html"))).unwrap();
            let r = page(Some(cause), false, None);
            assert_eq!(r.status().as_u16(), *status, "{cause}");
            assert_eq!(text(r).await.into_bytes(), want, "{cause}");
        }
        // Missing, unknown and upper-case causes.
        let want = std::fs::read(dir.join("e-unexpected.html")).unwrap();
        assert_eq!(text(page(None, false, None)).await.into_bytes(), want);
        assert_eq!(text(page(Some("nope"), false, None)).await.into_bytes(), want);
        // `NoRoles` finds the noroles text but not the sign-out controls (the lab's `e-upper`).
        let upper = text(page(Some("NoRoles"), false, None)).await;
        assert!(upper.contains("You don't have permission to open this page.") && !upper.contains("msgSignOut") && upper.contains("\"\";"));
    }

    #[test]
    fn transferred_pages_carry_the_error_headers() {
        let r = page(Some("noroles"), true, Some("Microsoft.Exchange.Management.ControlPanel.UrlNotFoundOrNoAccessException"));
        assert_eq!(r.headers()["x-frame-options"], "SameOrigin");
        assert!(r.headers()["x-ecp-error"].to_str().unwrap().ends_with("UrlNotFoundOrNoAccessException"));
        assert!(page(Some("noroles"), false, None).headers().get("x-frame-options").is_none());
    }
}

#[cfg(test)]
mod browser_tests {
    use super::*;

    /// `ErrorPage.OnPreRender` and `EncodingLabel.OnInit` for Internet Explorer and for no browser, against the lab's pages
    /// (`analysis/raw/ecp-captures/er-*`, never committed; skipped with a note without them).
    #[tokio::test]
    async fn the_error_page_follows_the_browser_as_the_lab_does() {
        const CAPS: &str = "/srv/exchange/analysis/raw/ecp-captures";
        let agents = [
            ("empty", ""),
            ("ie9", "Mozilla/5.0 (compatible; MSIE 9.0; Windows NT 6.1; Trident/5.0)"),
            ("ie11", "Mozilla/5.0 (Windows NT 10.0; Trident/7.0; rv:11.0) like Gecko"),
        ];
        let causes = ["noroles", "nocookies", "cannotaccessoptionswithbeparamorcookie"];
        let mut pages: Vec<(&str, &str, &str, bool)> = causes.iter().flat_map(|c| agents.iter().map(move |a| (*c, a.0, a.1, false))).collect();
        pages.push(("browsernotsupported", "ie6", "Mozilla/4.0 (compatible; MSIE 6.0; Windows NT 5.1; SV1)", true));
        for (cause, name, ua, transferred) in pages {
            let Ok(want) = std::fs::read_to_string(format!("{CAPS}/er-{cause}-{name}.body")) else {
                eprintln!("skipped: no lab captures of the error page");
                return;
            };
            // the copyright comment is left out on purpose
            let want: String = want.split_inclusive('\n').filter(|l| !l.contains("Copyright")).collect();
            let r = page_for(Some(cause), transferred, None, Browser::from_user_agent(ua));
            let got = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
            assert_eq!(String::from_utf8_lossy(&got), want, "{cause} {name}");
        }
    }
}
