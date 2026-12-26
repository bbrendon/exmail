//! The values of the pages of the `Default` / `DefaultPageBase` class: `/owa/` (default.aspx) and the pop-out window
//! (projection.aspx). What the class provides to the
//! template, evaluated by [`crate::template`] against the template of the client directory.
//!
//! Where a value depends on a setting exmail does not have (flighting, CDN, DAG, AD forest) it takes the value of the
//! Exchange default for an on-premises server, as recorded on the lab server (`analysis/90-owa.md`).

use crate::slabs::{Manifest, Slab};
use crate::template::{Page, Template, Val};
use base64::Engine;
use std::path::{Path, PathBuf};

const CLIENT_SETTINGS: &str = include_str!("data/client_settings.json");

/// What the page needs from the request and the mailbox.
pub struct Context {
    pub client_dir: PathBuf,
    pub client_id: String,
    pub query_keys: Vec<String>,
    pub user_agent: String,
    pub mailbox_guid: String,
    pub database_guid: String,
    pub forest: String,
    pub backend: String,
    pub frontend: String,
    pub vdir: String,
    /// The mailbox's culture (`UserContext.UserCulture`) and whether it is written right to left.
    pub culture: String,
    pub rtl: bool,
}

/// The newest installed client version under `prem/` (`UserContext.CurrentOwaVersion`).
pub fn client_version(client_dir: &Path) -> Option<String> {
    let mut best: Option<(Vec<u64>, String)> = None;
    for e in std::fs::read_dir(client_dir.join("prem")).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let parts: Option<Vec<u64>> = name.split('.').map(|p| p.parse().ok()).collect();
        if let Some(p) = parts.filter(|p| p.len() == 4)
            && best.as_ref().is_none_or(|(b, _)| p > *b)
        {
            best = Some((p, name));
        }
    }
    best.map(|(_, n)| n)
}

/// The client features that are on (`FeaturesManager.GetClientEnabledFeatures`): the enabled client settings.
pub fn enabled_features() -> Vec<String> {
    let f: Vec<String> = settings().into_iter().filter(|(_, v)| v.contains("\"Enabled\":true")).map(|(n, _)| n).collect();
    f
}

fn settings() -> Vec<(String, String)> {
    serde_json::from_str::<Vec<(String, String)>>(CLIENT_SETTINGS).expect("the client settings are valid JSON")
}

struct Resources {
    ctx: Context,
    version: String,
    boot: Slab,
    manifest: Manifest,
    features: Vec<String>,
    rtl: bool,
    /// deeplink.aspx, the page of class `Deeplink`.
    deeplink: bool,
}

fn js_string_encode(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '\'' => o.push_str("\\u0027"),
            '"' => o.push_str("\\u0022"),
            '<' => o.push_str("\\u003C"),
            '>' => o.push_str("\\u003E"),
            '&' => o.push_str("\\u0026"),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04X}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

impl Resources {
    fn prem(&self) -> PathBuf {
        self.ctx.client_dir.join("prem").join(&self.version)
    }
    fn rel(&self) -> String {
        format!("prem/{}", self.version)
    }
    fn locale_dir(&self) -> &'static str {
        if self.rtl { "rtl" } else { "0" }
    }
    fn query(&self, k: &str) -> bool {
        self.ctx.query_keys.iter().any(|q| q == k)
    }
    /// `DefaultPageBase.FormatResourceString`.
    fn format_resource(&self, link: &str) -> String {
        let mut l = link.to_owned();
        if self.query("bFS") || (self.query("aC") && !l.contains('?')) {
            l.push_str("?bO=1");
        }
        l.to_lowercase()
    }
    fn inline_javascript(&self, name: &str) -> Option<String> {
        read_text(&open_ci(&self.prem().join("scripts"), safe(name)?)?)
    }
    fn inline_image(&self, name: &str) -> Option<String> {
        let p = open_ci(&self.prem().join("resources/images").join(self.locale_dir()), safe(name)?);
        match p.and_then(|p| std::fs::read(p).ok()) {
            Some(b) => {
                let ext = Path::new(name).extension()?.to_string_lossy().into_owned();
                Some(format!("data:image/{ext};base64,{}", base64::engine::general_purpose::STANDARD.encode(b)))
            }
            None => Some(format!("{}/resources/images/{}/{name}", self.rel(), self.locale_dir())),
        }
    }
    /// `ThemedResource.GetFontLocale`: the style folder of the culture's script.
    fn font_locale(&self) -> &'static str {
        let c = self.ctx.culture.to_ascii_lowercase();
        let mut parts = c.split('-');
        let lang = parts.next().unwrap_or("");
        let traditional = parts.any(|p| matches!(p, "tw" | "hk" | "mo" | "hant" | "cht"));
        match lang {
            "ja" => "ja",
            "ko" => "ko",
            "zh" if traditional => "zht",
            "zh" => "zhs",
            _ => "0",
        }
    }
    /// `DefaultPageBase.InlineStyles`: the file wrapped in `<style>`, empty when it does not exist.
    fn inline_styles(&self, name: &str, locale_folder: bool, layout_specific: bool) -> Option<String> {
        let mut p = self.prem().join("resources/styles");
        if locale_folder {
            p = p.join(self.font_locale());
        }
        let mut file = safe(name)?.to_owned();
        if layout_specific && let Some(i) = file.rfind('.') {
            file = format!("{}.mouse{}", &file[..i], &file[i..]);
        }
        match open_ci(&p, &file).map(|f| read_text(&f).ok_or(())) {
            Some(Ok(t)) => Some(format!("<style>{t}</style>")),
            _ => Some(String::new()),
        }
    }
    fn boot_scripts(&self) -> Vec<String> {
        let list = if self.boot.packaged_sources.is_empty() { &self.boot.sources } else { &self.boot.packaged_sources };
        list.iter().map(|s| s.name.clone()).collect()
    }
    /// `WriteBootStringsAndStyles(true)`: the user-data embedded links of the boot slab.
    fn write_boot_strings_and_styles(&self, out: &mut String) {
        let strings = if self.boot.packaged_strings.is_empty() { &self.boot.strings } else { &self.boot.packaged_strings };
        let scripts = |out: &mut String, p: String| out.push_str(&format!("userScriptResources[userScriptResources.length] = {{ \"fileName\": \"{}\"}};\r\n", p.to_lowercase()));
        for s in strings {
            scripts(out, format!("{}/scripts/##lang##/{}", self.rel(), s.name.to_lowercase()));
        }
        scripts(out, format!("{}/scripts/globalize/globalize.culture.##culture##.js", self.rel()));
        for st in self.boot.styles() {
            let sprite = matches!(st.kind.as_deref(), Some(k) if k.eq_ignore_ascii_case("Sprite") || k.eq_ignore_ascii_case("HighResolution"));
            let dir = if sprite { format!("{}/resources/images/##locale##", self.rel()) } else { format!("{}/resources/styles/##locale##", self.rel()) };
            out.push_str(&format!("styleResources[styleResources.length] = {{ \"fileName\": \"{}/{}\"}};\r\n", dir.to_lowercase(), st.name.to_lowercase()));
        }
    }
    /// `UserSpecificResourceInjectorBase.WriteScriptBlock`.
    fn write_user_specific_scripts(&self, out: &mut String) {
        let theme = "base";
        let colors = self.theme_colors();
        out.push_str("var blockToAdd;");
        out.push_str(&format!(
            "setupUserSpecificResources('{}', '{theme}', '{}', '{}', {}, 'V2_6', 'V2017_08_18', '{}', 'obsoleteparam', [], {}, {}, {colors}, {{'theme':'{theme}'}}, false, '{}');\r\n",
            self.version,
            self.supported_culture(),
            self.language(false),
            if self.rtl { "true" } else { "false" },
            self.locale_dir(),
            DEFAULT_PAGE_VERSION,
            FONT_FAMILIES,
            self.language(true),
        ));
        out.push_str("userSpecificsLoaded = true;");
    }
    /// `DefaultPageBase.GetSupportedLanguageName`.
    fn language(&self, osf: bool) -> String {
        let base = self.prem().join("scripts");
        let base = if osf { base.join("ext") } else { base };
        let culture = self.ctx.culture.as_str();
        for c in [culture, culture.split('-').next().unwrap_or(culture)] {
            if open_ci(&base, c).is_some_and(|p| p.is_dir()) {
                return c.to_owned();
            }
        }
        "en".to_owned()
    }
    /// `DefaultPageBase.GetSupportedCultureName`.
    fn supported_culture(&self) -> String {
        let g = self.prem().join("scripts/globalize");
        let culture = self.ctx.culture.as_str();
        for c in [culture, culture.split('-').next().unwrap_or(culture)] {
            if open_ci(&g, &format!("globalize.culture.{c}.js")).is_some_and(|p| p.is_file()) {
                return c.to_owned();
            }
        }
        "en-us".to_owned()
    }
    /// `ThemeDataManager.GetThemeColors` for the base theme of the style manifest.
    fn theme_colors(&self) -> String {
        let styles = self.prem().join("resources/styles");
        let file = std::fs::read_to_string(styles.join("_fabric.color.variables.theme.base.less")).unwrap_or_default();
        let mut fabric: Vec<(String, String)> = Vec::new();
        let mut header: Vec<String> = Vec::new();
        for l in file.lines().filter(|l| !l.trim_start().starts_with("//") && l.contains("@color-")) {
            let parts: Vec<&str> = l.split([':', '=']).filter(|p| !p.is_empty()).collect();
            if parts.len() > 1 {
                let name = parts[0].trim_matches(|c| c == '@' || c == ' ' || c == '\t').to_owned();
                let color = parts[1].trim_matches(|c| c == ';' || c == ' ' || c == '\t').to_owned();
                if l.to_lowercase().contains("-o365cs") {
                    header.push(color);
                } else {
                    fabric.push((name, color));
                }
            }
        }
        let hex = |s: &str| if s.eq_ignore_ascii_case("transparent") || s.starts_with("rgb") || s.starts_with('#') { s.to_owned() } else { format!("#{s}") };
        let mut kv: Vec<(String, String)> = fabric;
        if header.len() >= 5 {
            let navmenu = header[2].clone();
            let last = header.get(5).cloned().unwrap_or_else(|| "#FFFFFF".to_owned());
            for (k, v) in ["topnavLinkBG", "topnavLinkBGrgb", "topnavBG", "topnavText", "navmenu", "appLauncherBG"]
                .iter()
                .zip([hex(&header[3]), header[4].clone(), hex(&header[3]), header[2].clone(), navmenu, last])
            {
                kv.push(((*k).to_owned(), v));
            }
        }
        format!("{{{}}}", kv.iter().map(|(k, v)| format!("'{k}':'{v}'")).collect::<Vec<_>>().join(","))
    }
    fn server_settings(&self) -> String {
        let rel = self.rel();
        let client_settings = format!("{{{}}}", settings().iter().map(|(n, v)| format!("{n}:{v}")).collect::<Vec<_>>().join(","));
        format!(
            "'version': '{v}','serverVersion': besver,'startTime': startLoadTime,'bootedFromAppcache': appCachedPage,'cdnEndpoint': '','mapControlUrl': '{map}','appDomainAppVirtualPath': '{vdir}','layout': layout,'uiCulture': userCultureVar,'uiLang': userLanguageVar,'osfLang': osfLanguageVar,'userCultureRtl': userCultureRtl,'uiTheme': clientTheme,'osfStringPath': '{rel}/scripts/ext/##culture##/osfruntime_strings.js','scriptsFolder': '{rel}/scripts','fallbackScriptsFolder': '{rel}/scripts','stringsFolder': '{rel}/scripts','fallbackStringsFolder': '{rel}/scripts','resourcesFolder': '{rel}/resources','clientSettings': {client_settings},'themedImagesFolderFormat': '{rel}/resources/images/#LCL','stylesFolderFormat': '{rel}/resources/styles/#LCL','stylesLocale': stylesLocale,'owaDeferrableSlabsEnabled': false,'offlineAppcacheVersion': '1','deprecatedHostName': false",
            v = self.version,
            map = MAP_CONTROL_URL,
            vdir = self.ctx.vdir,
        )
    }
    fn is_ie(&self) -> bool {
        self.ctx.user_agent.contains("MSIE") || self.ctx.user_agent.contains("Trident/")
    }
}

/// `File.ReadAllText`: UTF-8 without the byte order mark.
fn read_text(p: &Path) -> Option<String> {
    let t = std::fs::read_to_string(p).ok()?;
    Some(t.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(t))
}

/// Windows file names are case insensitive and the page asks for them in any case: finds the file of the directory.
fn open_ci(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.exists() {
        return Some(direct);
    }
    std::fs::read_dir(dir).ok()?.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name)).map(|e| e.path())
}

/// `InlineJavascript` and friends only read below the client directory.
fn safe(name: &str) -> Option<&str> {
    (!name.is_empty() && !name.contains("..") && !name.contains('/') && !name.contains('\\')).then_some(name)
}

const MAP_CONTROL_URL: &str = "https://www.bing.com/api/maps/mapcontrol";
/// `OwaServerConfiguration.OwaAppcacheVersion`.
const DEFAULT_PAGE_VERSION: i64 = 6;
/// `FontFamilyManager.GetFontFamily("0", "base")`.
const FONT_FAMILIES: &str = "{'font-family-light':'\"wf_segoe-ui_light\", \"Segoe UI Light\", \"Segoe WP Light\", \"Segoe UI\", \"Segoe WP\", Tahoma, Arial, sans-serif','font-family-semilight':'\"wf_segoe-ui_semilight\", \"Segoe UI Semilight\", \"Segoe WP Semilight\", \"Segoe UI\", \"Segoe WP\", Tahoma, Arial, sans-serif','font-family-regular':'\"wf_segoe-ui_normal\", \"Segoe UI\", \"Segoe WP\", Tahoma, Arial, sans-serif','font-family-semibold':'\"wf_segoe-ui_semibold\", \"Segoe UI Semibold\", \"Segoe WP Semibold\", \"Segoe UI\", \"Segoe WP\", Tahoma, Arial, sans-serif'}";

fn s(v: impl Into<String>) -> Option<Val> {
    Some(Val::Str(v.into()))
}
fn b(v: bool) -> Option<Val> {
    Some(Val::Bool(v))
}

impl Page for Resources {
    fn value(&self, path: &str) -> Option<Val> {
        let path = path.strip_prefix("this.").unwrap_or(path);
        let rel = self.rel();
        match path {
            // constants of DefaultPageBase
            "AuthRedirectTimeField" => s("authRedirectTime"),
            "Canary15Profile.OwaCanaryName" => s("X-OWA-CANARY"),
            "Default.ProtoInheritEnabledField" => s("protoInheritEnabled"),
            "AuthParamName" => s("authRedirect"),
            "ClientExistingVersionParam" => s("cver"),
            "VersionParam" => s("ver"),
            "VersionChangeParam" => s("vC"),
            "DefaultPageBase.BootOnlineParam" => s("bO"),
            "DefaultPageBase.AppCacheVersionRequestRetryQueryParam" => s("acver"),
            "DefaultPageBase.CompositeResourceRequestQueryParam" => s("crr"),
            "DefaultPageBase.CompositeResourceRequestRetryQueryParam" => s("crrretry"),
            "RetryCompositeResourceRequest" => s("RetryCrrRequest"),
            "AppCachedPageVar" => s("appCachedPage"),
            "LayoutVar" => s("layout"),
            "StylesLocaleVar" => s("stylesLocale"),
            "UserLanguageVar" => s("userLanguageVar"),
            "OsfLanguageVar" => s("osfLanguageVar"),
            "UserCultureVar" => s("userCultureVar"),
            "UserCultureRtlVar" => s("userCultureRtl"),
            "UserScriptResourcesVar" => s("userScriptResources"),
            "StyleSheetResourcesVar" => s("styleResources"),
            "ServerVersionVar" => s("sver"),
            "BackEndServerVersionVar" => s("besver"),
            "LastClientVersionVar" => s("lcver"),
            "ThemeVar" => s("clientTheme"),
            "StartLoadTimeVarName" => s("startLoadTime"),
            "HeaderImageBlockId" => s("HeaderImages"),
            "FontLocaleStyleBlockId" => s("FontLocaleStyles"),
            "ThemedColorStyleBlockId" => s("ThemedColorStyles"),
            "LanguageReplacementMarker" => s("##lang##"),
            "CultureReplacementMarker" => s("##culture##"),
            "LocaleReplacementMarker" => s("##locale##"),
            "PayloadClassName" => s("PageDataPayload"),
            "LayoutType.Mouse" => s("Mouse"),
            "UserAgent.LayoutString" => s("mouse"),
            "LayoutType.TouchWide" => s("TouchWide"),
            "LayoutType.TouchNarrow" => s("TouchNarrow"),
            "UserAgent.Layout" => s("Mouse"),
            // the user and the server
            "Context" => Some(Val::Null),
            "TenantId" => s(""),
            "MdbGuid" => s(self.ctx.database_guid.clone()),
            "MbxGuid" => s(self.ctx.mailbox_guid.clone()),
            "NetId" => s("0000000000000000"),
            "WebSessionType" => s("0"),
            "DagName" => s("DagNotFound"),
            "ForestName" => s(self.ctx.forest.clone()),
            "NavigationFrontEnd" => s(self.ctx.frontend.clone()),
            "NavigationBackEnd" => s(self.ctx.backend.clone()),
            "OwaClientId" => s(self.ctx.client_id.clone()),
            "VersionString" | "Globals.ApplicationVersion" => s(self.version.clone()),
            "DefaultPageVersion" => Some(Val::Int(DEFAULT_PAGE_VERSION)),
            "OwaTitle" => s("Outlook"),
            "OwaReferrerContent" => s("never"),
            "OutlookAppStoreId" | "DraftItemId" | "BootTraceUrl" | "AriaTenantToken" => s(""),
            "IsPremiumConsumerMailbox" => s("0"),
            "LogOffOwaUrl" => s(format!("{}/logoff.owa", self.ctx.vdir)),
            "CdnVersionCheckUrl" => s(format!("{rel}/scripts/cdnversioncheck.js")),
            "CacheType" => s("0"),
            "CacheStatusClientQueryParamWithValue" => s("appcacheclient=0"),
            // culture
            "IsRtl" => b(self.rtl),
            "UICulture" => s(self.ctx.culture.clone()),
            "UserLanguage" => s(self.language(false)),
            "OsfLanguage" => s(self.language(true)),
            "Theme" => s("base"),
            "ThemeStyleCultureDirectory" => s(self.locale_dir()),
            "ThemedColorTemplateValue" => s(self.theme_template()),
            "Strings.StartingOWA" => s("Starting..."),
            "Strings.TakingTooLong" => s("Still working on it..."),
            "Strings.OpeningMailbox" => s("Opening your mailbox..."),
            "Strings.AlmostThere" => s("Almost there..."),
            "EncodingErrorMessage" => s(ENCODING_ERROR),
            // folders
            "BootScriptsFolder" => s(format!("{rel}/scripts")),
            "BootResourcesFolder" => s(format!("{rel}/resources")),
            "BootStylesFolder" => s(format!("{rel}/resources/styles")),
            "BootFontsFolder" => s(format!("{rel}/resources/styles/fonts")),
            "BootUnversionedFontsFolder" => s("prem/fonts"),
            "BootImagesFolder" | "BootThemedStylesFolder" => s(format!("{rel}/resources/images/{}", self.locale_dir())),
            "BootThemedTokenImagesFolder" => s(format!("{rel}/resources/themes/@theme/images/{}", self.locale_dir())),
            "LogoImageFileName" => s("owa_logo.mouse.png"),
            "SlabsManifest" => self.manifest.slabs_json(&self.features).ok().map(Val::Str),
            // `Deeplink.ServerSettings` (the lean boot of `leanMode` needs `OwaLeanBootFraming`, which is off).
            "ServerSettings" if self.deeplink => s(self.server_settings() + ",'bootType': 'StandardDeepLinkCompose',"),
            "ServerSettings" => s(self.server_settings()),
            // switches (variant configuration defaults of an on-premises server, as recorded)
            "IsCacheEnabledClient" | "IsFastClientAuthRedirectEnabled" | "CompositeSessionData" | "RecoveryBoot" | "IsClientInOfflineMode"
            | "CheckCdnVersionAvailability" | "IsMowaAlt2Session" | "IsVNextEnabled" | "AddAndValidateSessionDataClientOptinPrecondition"
            | "IsAriaLoggingEnabled" | "PrototInheritEnabled" | "IsSlabManifestDirectToStreamEnabled"
            | "IsOWASessionDataParalellRequestsEnabled" | "UserAgent.IsAndroid" => b(false),
            "ForcePLTOnVersionChange" | "AllowCachedBootOnNewerClients" => b(true),
            _ => None,
        }
    }

    fn call(&self, name: &str, args: &[Val]) -> Option<Val> {
        let a0 = args.first().map(Val::text).unwrap_or_default();
        match name {
            "FormatResourceString" => s(self.format_resource(&a0)),
            "InlineJavascript" => self.inline_javascript(&a0).map(Val::Str),
            "InlineImage" => self.inline_image(&a0).map(Val::Str),
            "InlineStyles" => self.inline_styles(&a0, args.get(1) == Some(&Val::Bool(true)), args.get(2) == Some(&Val::Bool(true))).map(Val::Str),
            // `DefaultPageBase.InlineFontCss` / `InlineFabricCss` (the theme is `base`).
            "InlineFontCss" => self.inline_styles(&format!("fabric.font.{}.css", self.font_locale()), false, false).map(Val::Str),
            "InlineFabricCss" => self.inline_styles("fabric.color.theme.base.css", false, false).map(Val::Str),
            "InlineBase64EncodedManifest" => {
                let p = self.ctx.client_dir.join(safe(&a0)?);
                s(base64::engine::general_purpose::STANDARD.encode(std::fs::read(p).ok()?))
            }
            "GetBootScripts" => Some(Val::List(self.boot_scripts())),
            "GetCdnEndpointForResources" => s(""),
            "UserAgent.IsBrowserIE" => b(self.is_ie()),
            "UserAgent.IsBrowserIE9" => b(self.ctx.user_agent.contains("MSIE 9")),
            "UserAgent.IsBrowserIE10Plus" => b(self.is_ie() && !self.ctx.user_agent.contains("MSIE 9") && !self.ctx.user_agent.contains("MSIE 8")),
            "IsProgressBarEnabled" => b(false),
            "DefaultPageBase.IsPalEnabled" => b(false),
            "string.IsNullOrEmpty" => b(args.first().is_none_or(|v| v.text().is_empty())),
            "HttpUtility.JavaScriptStringEncode" => s(js_string_encode(&a0)),
            _ => None,
        }
    }

    fn statement(&self, name: &str, out: &mut String) -> bool {
        match name {
            "WriteBootStringsAndStyles" => self.write_boot_strings_and_styles(out),
            "WriteUserSpecificScripts" => self.write_user_specific_scripts(out),
            "WriteSlabsManifest" => match self.manifest.slabs_json(&self.features) {
                Ok(j) => out.push_str(&j),
                Err(_) => return false,
            },
            _ => return false,
        }
        true
    }
}

const ENCODING_ERROR: &str = "Outlook requires your browser to use UTF-8 encoding. For your protection, you'll be signed out. Please set your browser encoding to UTF-8 and sign in again.";

impl Resources {
    /// `ThemeDataManager.GetStyleTemplate`: the lines of the theme mixin that are not comments, joined.
    fn theme_template(&self) -> String {
        let p = self.prem().join("resources/styles/_fabric.color.mixins.theme.less");
        let t = read_text(&p).unwrap_or_default();
        t.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with("//") && !l.trim_start().starts_with(".o365")).collect::<Vec<_>>().join("")
    }
}

/// Renders a page of the client directory (`default.aspx`, `projection.aspx`, `deeplink.aspx`) for a user. `Err`: the client files are
/// missing or unusable.
pub fn render(ctx: Context, page: &str) -> Result<String, String> {
    let version = client_version(&ctx.client_dir).ok_or("no OWA client version in the client directory")?;
    let template = std::fs::read_to_string(ctx.client_dir.join(page)).map_err(|e| format!("{page}: {e}"))?;
    let template = Template::parse(template.trim_start_matches('\u{feff}'))?;
    let features = enabled_features();
    let manifest = Manifest::load(&ctx.client_dir, &version)?;
    let boot = manifest.boot_slab(&features)?;
    let rtl = ctx.rtl;
    let res = Resources { ctx, version, boot, manifest, features, rtl, deeplink: page == "deeplink.aspx" };
    template.render(&res)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client directory with a template of our own (not Exchange's) that uses the page members the real one does.
    fn client() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::create_dir_all(p.join("prem/15.2.1.2/manifests")).unwrap();
        std::fs::create_dir_all(p.join("prem/15.2.1.2/scripts/en-US")).unwrap();
        std::fs::create_dir_all(p.join("prem/15.2.1.2/scripts/globalize")).unwrap();
        std::fs::create_dir_all(p.join("prem/15.2.1.2/resources/images/0")).unwrap();
        std::fs::create_dir_all(p.join("prem/15.2.1.2/resources/styles")).unwrap();
        std::fs::create_dir_all(p.join("prem/9.9.9")).unwrap();
        std::fs::write(p.join("prem/15.2.1.2/scripts/globalize/globalize.culture.en-us.js"), "x").unwrap();
        std::fs::write(p.join("prem/15.2.1.2/scripts/Default.js"), "\u{feff}var d=1;").unwrap();
        std::fs::write(p.join("prem/15.2.1.2/resources/styles/controlstyles.css"), ".a{}").unwrap();
        std::fs::write(
            p.join("prem/15.2.1.2/manifests/slabmanifest.standard.mouse.xml"),
            r#"<slabManifest><slab name="boot"><bindings><binding><scope>OWAFrame</scope><packagedSources><source name="boot.0.mouse.js" layout="Mouse"/></packagedSources><packagedStrings><source name="s.js"/></packagedStrings></binding></bindings></slab>
<slab name="other"><bindings><binding><sources><source name="o.js"/></sources></binding></bindings></slab></slabManifest>"#,
        )
        .unwrap();
        std::fs::write(
            p.join("default.aspx"),
            "<%@ Page Language=\"c#\" %>\r\n<%@ Import Namespace=\"x\" %>\r\n<html dir=\"<%=IsRtl ? \"rtl\" : \"ltr\"%>\"><%-- c --%>\r\n<% if (IsCacheEnabledClient) { %>cached<% } else { %>online<% } %>\r\n\
             <%= InlineJavascript(\"Default.js\") %>|<%= InlineStyles(\"controlstyles.css\") %>|<%= Strings.StartingOWA %>|<%= UserLanguage %>|<%= VersionString %>\r\n\
             <% foreach(var script in GetBootScripts()) { %>[<%= FormatResourceString(BootScriptsFolder + \"/\" + script) %>]<% } %>\r\n\
             <% WriteBootStringsAndStyles(true); %>\r\n<%= SlabsManifest %>\r\n",
        )
        .unwrap();
        dir
    }

    fn ctx(dir: &Path) -> Context {
        Context {
            client_dir: dir.to_owned(),
            client_id: "A".repeat(32),
            query_keys: vec![],
            user_agent: "Mozilla/5.0".into(),
            mailbox_guid: "mbx".into(),
            database_guid: "db".into(),
            forest: "contoso.com".into(),
            backend: "MX".into(),
            frontend: "MX.CONTOSO.COM".into(),
            vdir: "/owa".into(),
            culture: "en-US".into(),
            rtl: false,
        }
    }

    #[test]
    fn the_template_of_the_client_directory_is_filled_with_our_values() {
        let dir = client();
        let html = render(ctx(dir.path()), "default.aspx").unwrap();
        // The newest version is used, a BOM of the script is dropped, directives leave no lines, files are found in any case.
        assert!(html.starts_with("\r\n<html dir=\"ltr\">") || html.starts_with("<html dir=\"ltr\">"), "{html}");
        assert!(html.contains("online"), "{html}");
        assert!(html.contains("var d=1;|<style>.a{}</style>|Starting...|en-US|15.2.1.2"), "{html}");
        assert!(html.contains("[prem/15.2.1.2/scripts/boot.0.mouse.js]"), "{html}");
        assert!(html.contains("userScriptResources[userScriptResources.length] = { \"fileName\": \"prem/15.2.1.2/scripts/##lang##/s.js\"};"), "{html}");
        assert!(html.contains("globalize.culture.##culture##.js"), "{html}");
        assert!(html.contains("\"other\":{\"Dependencies\":[],\"Types\":[],\"Templates\":[],\"Styles\":[],\"Configurations\":[],\"Sources\":[{\"name\":\"o.js\"}]"), "{html}");
    }

    #[test]
    fn a_missing_client_directory_is_an_error_not_a_blank_page() {
        let dir = tempfile::tempdir().unwrap();
        assert!(render(ctx(dir.path()), "default.aspx").is_err());
    }

    #[test]
    fn a_template_value_we_do_not_have_is_an_error() {
        let dir = client();
        std::fs::write(dir.path().join("default.aspx"), "<%= SomethingNew %>").unwrap();
        assert!(render(ctx(dir.path()), "default.aspx").unwrap_err().contains("SomethingNew"));
    }

    #[test]
    fn inline_files_cannot_leave_the_directory() {
        assert!(safe("../x").is_none());
        assert!(safe("a/b").is_none());
        assert!(safe("Default.js").is_some());
    }
}
