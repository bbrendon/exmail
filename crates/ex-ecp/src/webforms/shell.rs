//! The code behind of the shell page (`_Default`), of `CommonMaster` and `SlabHandler`, and the navigation tree
//! (`NavigationTreeNode`, `EacSiteMapProvider`).

use super::authz::Config;
use super::ecp::{self, Cmd, DropCmds, Sprite};
use super::engine::{Builder, Ctl, Env, K, Res, Unsupported, load_doc, merge_master, resolve, unsupported};
use super::markup::Xml;
use super::render::{Ctx, render_all};
use super::writer::Writer;
use std::collections::HashMap;

/// `_Default.TopNav`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TopNav {
    NoTopNav,
    Metro,
}

#[derive(Clone, Debug, Default)]
pub struct NavNode {
    pub id: String,
    pub title: String,
    pub format: Option<String>,
    pub url: String,
    pub no_cache: bool,
    pub selected: usize,
    pub content_page: bool,
    pub children: Vec<NavNode>,
}

pub(super) fn json_dc(s: &str) -> String {
    // DataContractJsonSerializer: `"` `\` `/` and control characters escaped
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '/' => o.push_str("\\/"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

impl NavNode {
    /// `NavigationTreeNode` as `DataContractJsonSerializer` writes it: members in name order, defaults left out.
    pub fn to_json(&self) -> String {
        let mut s = String::from("{\"__type\":\"NavigationTreeNode:ECP\"");
        if !self.children.is_empty() {
            s.push_str(&format!(",\"Children\":[{}]", self.children.iter().map(NavNode::to_json).collect::<Vec<_>>().join(",")));
        }
        if let Some(f) = &self.format {
            s.push_str(&format!(",\"Format\":{}", json_dc(f)));
        }
        s.push_str(&format!(",\"ID\":{}", json_dc(&self.id)));
        if self.no_cache {
            s.push_str(",\"NoCache\":true");
        }
        if self.selected != 0 {
            s.push_str(&format!(",\"Selected\":{}", self.selected));
        }
        s.push_str(&format!(",\"Title\":{},\"Url\":{}}}", json_dc(&self.title), json_dc(&self.url)));
        s
    }

    fn has_content_page(&self) -> bool {
        self.content_page || self.children.iter().any(NavNode::has_content_page)
    }
}

/// State shared between the code behind and the render of one page.
#[derive(Default)]
pub struct PageState {
    pub nav: Option<NavNode>,
    pub show_admin: bool,
    pub top_nav: Option<TopNav>,
    pub has_hybrid: bool,
    pub master_role: String,
    pub alert_bar: bool,
    pub name_command: Option<Cmd>,
    pub help_command: Option<Cmd>,
    pub display_name: String,
    pub rbac_data: Vec<(String, bool)>,
    /// `IThemable.FeatureSet == Options`: the options theme (`ThemeManager.GetDefaultThemeName`).
    pub options_theme: bool,
}

/// What a rendered page needs the transport to do.
pub struct PageResult {
    pub html: String,
    /// `Cache-Control: no-cache, no-store`.
    pub no_cache: bool,
    /// `Util.RenderXDomainChecker` removed `X-Frame-Options` (the page may be framed).
    pub drop_frame_options: bool,
}

fn resource(env: &Env, spec: &str) -> Res<String> {
    // `$resources: Strings,Mailboxes`
    let Some(r) = spec.trim().strip_prefix("$resources:") else { return Ok(spec.to_owned()) };
    let (t, k) = r.trim().split_once(',').ok_or_else(|| Unsupported(format!("resource expression {spec}")))?;
    // OwaOptionStrings (the options UI, assembly Clients.Strings) are not available: those nodes belong to the options pages,
    // which are refused (`rfr=owa`) or removed from the tree before it is rendered.
    if t.trim() == "OwaOptionStrings" {
        return Ok(env.strings.get(t.trim(), k.trim()).unwrap_or_default());
    }
    env.string(t.trim(), k.trim())
}

/// `XmlSiteMapProvider` with security trimming: the accessible nodes only.
fn build_node(env: &Env, cfg: &Config, x: &Xml) -> Res<Option<NavNode>> {
    let url = x.attr("url").unwrap_or("");
    // Its role is there for `Get-ExchangeCertificate`, but nearly none of the page's other cmdlets and services is.
    if url.eq_ignore_ascii_case("CertMgmt/Certificates.aspx") {
        return Ok(None);
    }
    if !url.is_empty() && !cfg.url_allowed(env.roles, url) {
        return Ok(None);
    }
    let mut n = NavNode {
        id: x.attr("id").unwrap_or("").to_owned(),
        title: resource(env, x.attr("title").unwrap_or(""))?,
        format: match x.attr("entFormat") {
            Some(f) => Some(resource(env, f)?),
            None => None,
        },
        url: format!("/ecp/{url}"),
        no_cache: x.attr("noCache").is_some_and(|v| v.eq_ignore_ascii_case("true")),
        content_page: x.attr("contentPage").is_some_and(|v| v.eq_ignore_ascii_case("true")),
        ..NavNode::default()
    };
    for c in x.children.iter().filter(|c| c.name.eq_ignore_ascii_case("siteMapNode")) {
        if let Some(cn) = build_node(env, cfg, c)?
            && cn.has_content_page()
        {
            n.children.push(cn);
        }
    }
    Ok(Some(n))
}

/// `_Default.CreateNavTree`.
pub(super) fn create_nav_tree(env: &Env, cfg: &Config) -> Res<NavNode> {
    let sm = cfg.site_map().ok_or_else(|| Unsupported("Web.sitemap missing".into()))?;
    let root = sm.child("siteMapNode").ok_or_else(|| Unsupported("Web.sitemap without a root".into()))?;
    match build_node(env, cfg, root)? {
        Some(n) if n.has_content_page() => Ok(n),
        _ => unsupported("no accessible page in the site map"),
    }
}

/// `_Default.SelectStartPage`.
fn select_start_page(env: &Env, node: &mut NavNode, url: Option<&str>, id: &str) -> bool {
    if node.id.eq_ignore_ascii_case(id) || url.is_some_and(|u| node.url.eq_ignore_ascii_case(u)) {
        return true;
    }
    let mut flag = false;
    for i in 0..node.children.len() {
        flag = select_start_page(env, &mut node.children[i], url, id);
        if flag {
            node.selected = i;
            if node.children[i].children.is_empty()
                && let Some(q) = env.query_value("q").filter(|q| !q.is_empty())
            {
                node.children[i].url = format!("{}?{q}", node.children[i].url);
            }
            break;
        }
    }
    flag
}

fn selected_node(root: &NavNode, level: usize) -> Option<&NavNode> {
    let mut n = root;
    for _ in 0..=level {
        n = n.children.get(n.selected)?;
    }
    Some(n)
}

const TOP_NAV_CLASS: &str = "defaultTopNav";

/// `_Default.OnLoad` (the parts that decide the markup).
fn default_on_load(env: &Env, cfg: &Config, root: &mut Ctl) -> Res<PageState> {
    let mut st = PageState::default();
    let mut tree = create_nav_tree(env, cfg)?;
    st.has_hybrid = env.query_value("xprs").is_some_and(|v| !v.is_empty());
    // InitFeatureSetAndStartPage
    let selected;
    let mut show_admin: Option<bool> = None;
    match env.query_value("p").filter(|p| !p.is_empty() && p != "helpdesk") {
        Some(p) => {
            selected = select_start_page(env, &mut tree, Some(&format!("/ecp/{p}")), &p);
            if selected {
                show_admin = Some(tree.children.get(tree.selected).is_some_and(|c| c.id == "myorg"));
            }
        }
        None => {
            if let Some(r) = env.query_value("rfr").filter(|r| !r.is_empty()) {
                match r.to_ascii_lowercase().as_str() {
                    "owa" | "olk" => show_admin = Some(false),
                    "admin" => show_admin = Some(true),
                    _ => {}
                }
            }
            let admin = show_admin.unwrap_or_else(|| env.roles.is_in_role("ControlPanelAdmin"));
            show_admin = Some(admin);
            selected = select_start_page(env, &mut tree, None, if admin { "myorg" } else { "myself" });
        }
    }
    if selected {
        if tree.children.get(tree.selected).is_some_and(|c| c.id == "myself") {
            tree.children.truncate(2);
        } else if tree.children.first().is_some_and(|c| c.id == "myself") {
            tree.children.remove(0);
            tree.selected = 0;
        }
    }
    if !selected {
        // UrlNotFoundOrNoAccessException -> error.aspx?cause=urlnotfoundornoaccess
        return unsupported("start page not found or not accessible");
    }
    let admin = show_admin.unwrap_or(false);
    st.show_admin = admin;
    st.options_theme = !admin;
    // InitTopNav
    let top = match env.query_value("topnav").filter(|t| !t.is_empty()) {
        Some(t) => match t.parse::<i64>() {
            Ok(1) => TopNav::Metro,
            Ok(0) => TopNav::NoTopNav,
            _ => return unsupported("topnav other than 0 or 1"),
        },
        None => {
            if env.roles.is_in_role("MailboxFullAccess") {
                TopNav::Metro
            } else {
                TopNav::NoTopNav
            }
        }
    };
    st.top_nav = Some(top);
    st.display_name = env.user_name.to_owned();
    let helpdesk = tree.children.iter().any(|c| c.id == "helpdesk");
    if top == TopNav::Metro {
        st.name_command = Some(name_command(env, helpdesk, admin)?);
        st.help_command = Some(help_command(env, admin)?);
    }
    // controls the code behind hides
    if let Some(c) = root.find_mut("nameDropDown") {
        c.visible = top == TopNav::Metro;
    }
    if let Some(c) = root.find_mut("helpControl") {
        c.visible = top == TopNav::Metro;
    }
    if let Some(c) = root.find_mut("notificationTemplate") {
        c.visible = admin;
    }
    if let Some(c) = root.find_mut("ntfIcon") {
        c.visible = admin && top == TopNav::Metro;
    }
    // ClientRbac.GetRbacData
    for k in ["Enterprise", "LiveID", "HybridAdmin", "MyBaseOptions", "Get-Notification", "Onboarding", "SetupHybridConfiguration"] {
        st.rbac_data.push((k.to_owned(), env.roles.is_in_role(k)));
    }
    st.nav = Some(tree);
    Ok(st)
}

/// `_Default.BuildNameDropDown`.
fn name_command(env: &Env, helpdesk: bool, admin: bool) -> Res<Cmd> {
    let mut cmds = Vec::new();
    // NavigationUtil.ShouldRenderOwaLink (EcpUrl.OwaVDir = "/owa/" in the lab): not for the administrator UI, not when launched from Outlook
    if !admin && !launched_from_outlook(env) && env.roles.is_in_role("Mailbox+OWA+MailboxFullAccess") {
        let mut c = Cmd::new("MailLnk", &env.string("Strings", "MyMail")?);
        c.on_click = Some("JumpTo('/owa/', true);".into());
        cmds.push(c);
    }
    if helpdesk {
        let mut c = Cmd::new("Helpdesk", &env.string("Strings", "EntryOnBehalfOf")?);
        c.on_click = Some("JumpTo('helpdesk');".into());
        cmds.push(c);
    }
    // NavigationUtil.ShouldRenderLogoutLink
    if env.roles.is_in_role("MailboxFullAccess+!DelegatedAdmin+!ByoidAdmin") {
        if !cmds.is_empty() {
            cmds.push(Cmd::separator());
        }
        let mut c = Cmd::new("SignOff", &env.string("Strings", "SignOff")?);
        c.on_click = Some("Navigation.SignOut();".into());
        cmds.push(c);
    }
    if cmds.is_empty() {
        return unsupported("empty name drop down");
    }
    let mut d = Cmd::new("UserName", env.user_name);
    d.drop = Some(DropCmds { default_name: String::new(), cmds });
    Ok(d)
}

/// `NavigationUtil.LaunchedFromOutlook`.
fn launched_from_outlook(env: &Env) -> bool {
    env.query_value("rfr").is_some_and(|r| r.eq_ignore_ascii_case("olk"))
}

/// `NavigationHelpControl.OnInit` (+ `InAdminUI`).
fn help_command(env: &Env, admin: bool) -> Res<Cmd> {
    let help_url = if admin {
        format!("http://technet.microsoft.com/{}/library/ms.exch.eac.Default(EXCHG.150).aspx?v={}&l=0", env.culture, env.build)
    } else {
        // HelpProvider.ConstructHelpRenderingUrl(lcid, OwaHelpExperience.Premium, helpId, RenderingMode.Desktop): no service plan
        // (on premises) -> namespace OLWAENDUSER, ver 25. The control panel's culture is en-US (LCID 1033).
        format!("http://o15.officeredir.microsoft.com/r/rlidOfficeWebHelp?p1=OLWAENDUSER&clid=1033&ver=25&v={}&mode=Desktop&helpid=ms.exch.owao.OwaOptionsDefault", env.build)
    };
    let mut cmds = Vec::new();
    let mut h = Cmd::new("ContextualHelp", &env.string("Strings", "Help")?);
    h.on_click = Some(format!("PopupWindowManager.showContextualHelp('{}', {});", ecp::js_encode(&help_url), if admin { "false" } else { "true" }));
    cmds.push(h);
    let mut f = Cmd::new("FVA", &env.string("Strings", "FVAToggleText")?);
    f.handler = Some("FVAHelpEnabledToggleCommandHandler".into());
    cmds.push(f);
    let mut p = Cmd::new("PerformanceConsole", &env.string("Strings", "PerformanceConsole")?);
    p.visible = false;
    p.handler = Some("ShowPerfConsoleCommandHandler".into());
    cmds.push(p);
    let mut l = Cmd::new("CmdletLogging", &env.string("Strings", "CmdLogButtonText")?);
    l.on_click = Some("CmdletLoggingNavHelper.OpenCmdletLoggingWindow('CmdletLogging');".into());
    l.visible = admin;
    cmds.push(l);
    let mut pr = Cmd::new("Privacy", &env.string("Strings", "Privacy")?);
    pr.on_click = Some("PopupWindowManager.showHelpClient('https://privacy.microsoft.com/privacystatement');".into());
    cmds.push(pr);
    let mut c = Cmd::new("Copyright", &env.string("Strings", "CopyRight")?);
    c.on_click = Some("PopupWindowManager.showHelpClient('http://go.microsoft.com/fwlink/p/?LinkId=624710');".into());
    cmds.push(c);
    let mut d = Cmd::new("Help", "");
    d.sprite = Sprite::HelpCommand;
    d.alt = env.string("Strings", "Help")?;
    d.drop = Some(DropCmds { default_name: "ContextualHelp".into(), cmds });
    Ok(d)
}

// ---- code blocks of default.aspx -----------------------------------------------------------------------------------

pub fn render_css_links(cx: &mut Ctx, extra: &[&str]) -> Res<()> {
    let rtl = cx.env.is_rtl();
    let c = cx.env.culture.to_ascii_lowercase();
    let main = match c.as_str() {
        "zh-tw" | "zh-hk" | "zh-mo" | "zh-cht" | "zh-hant" => "main_zht",
        "zh-cn" | "zh-sg" | "zh-chs" | "zh-hans" | "zh" => "main_zhs",
        "ja-jp" | "ja" => "main_ja",
        "ko-kr" | "ko" => "main_ko",
        "vi-vn" | "vi" => "main_vi",
        "id-id" | "id" => "main_in",
        "ur-pk" | "ur" => "main_ur",
        _ => "main_default",
    };
    let mut files = vec![format!("{main}{}.css", if rtl { "-rtl" } else { "" })];
    for e in extra {
        let stem = e.strip_suffix(".css").unwrap_or(e);
        files.push(format!("{stem}{}.css", if rtl { "-rtl" } else { "" }));
    }
    for f in files {
        let u = cx.theme(&f);
        cx.w.write_direct(&format!("<link href=\"{u}\" type=\"text/css\" rel=\"stylesheet\" />"));
    }
    Ok(())
}

pub fn render_top_nav_begin(cx: &mut Ctx) -> Res<()> {
    let class = match cx.page.top_nav {
        Some(TopNav::NoTopNav) => "hidden",
        Some(TopNav::Metro) => TOP_NAV_CLASS,
        None => return unsupported("top navigation not initialized"),
    };
    cx.w.write_direct(&format!("<div id=\"topNavZone\" role=\"banner\" umc-topregion=\"true\" class=\"{class}\">"));
    if cx.page.top_nav == Some(TopNav::Metro) {
        // RenderMetroTopNav, administrator branch (on premises: not a data center, no Office365D icon, no cross-premise link)
        if cx.env.roles.is_in_role("ControlPanelAdmin") && cx.page.show_admin {
            let ent = cx.env.string("Strings", "Enterprise")?;
            let o365 = cx.env.string("Strings", "Office365")?;
            cx.w.write_direct("<div class='topNav topNavO365Icon NavigationSprite Office365Icon'></div>");
            cx.w.write_direct(&format!("<a href='#' class='topNav topNavSelected' id='enterprise' tabindex='-1' title='{ent}'><span class='topLeftNav'>{ent}</span></a>"));
            cx.w.write_direct(&format!("<a href='http://go.microsoft.com/fwlink/p/?LinkId=258351' id='office365' class='topNav' target='_blank' title='{o365}'><span class='topLeftNav'>{o365}</span></a>"));
        } else {
            cx.w.write_direct("<div class=\"topLeftNav NavigationSprite OwaBrand\"></div>");
        }
    }
    Ok(())
}

pub fn render_title_bar(cx: &mut Ctx) -> Res<()> {
    if cx.page.show_admin {
        let h = cx.env.string("ClientStrings", "EnterpriseMainHeader")?;
        let extra = if cx.page.top_nav == Some(TopNav::NoTopNav) { "noTopNavTitleBar" } else { "" };
        cx.w.write_direct(&format!("<div id=\"titleBar\" class=\" titleBar {extra}\" ><div class=\"mainHeader\"><span>{h}</span></div></div>"));
    }
    Ok(())
}

pub fn render_middle_nav(_cx: &mut Ctx) -> Res<()> {
    // administrators have no return-to-OWA link; the options UI is refused earlier
    Ok(())
}

pub fn main_nav_class(cx: &Ctx) -> &'static str {
    match cx.page.top_nav {
        Some(TopNav::NoTopNav) => "noTopNavMainNav",
        _ => "defaultMainNav",
    }
}

/// `_Default.UpdateNavZoneHtml`.
pub fn update_nav_zone(cx: &mut Ctx, level: usize) -> Res<()> {
    let Some(root) = cx.page.nav.clone() else { return unsupported("navigation tree missing") };
    if level == 1 && !cx.page.show_admin {
        let o = cx.env.string("OwaOptionStrings", "Options")?;
        cx.w.write_direct(&format!("<div id=\"priNavHeader\"><span>{o}</span></div>"));
    }
    let Some(sel) = selected_node(&root, level - 1) else { return Ok(()) };
    if sel.children.is_empty() {
        return Ok(());
    }
    let suffix = cx.env.string("ClientStrings", if level == 1 { "PrimaryNavigation" } else { "SecondaryNavigation" })?;
    if level == 1 {
        cx.w.write_direct("<ul>");
    }
    for (j, n) in sel.children.iter().enumerate() {
        let on = j == sel.selected;
        if level == 1 {
            cx.w.write_direct(&format!(
                "<li id=\"Menu_{}\" class=\"{}\"><span><a class=\"priNavLnk\" href=\"#\" aria-expanded=\"{}\" aria-label=\"{} {suffix}\">{}</a></span></li>",
                n.id,
                if on { "priSelected" } else { "" },
                on,
                n.title,
                n.title
            ));
        } else {
            cx.w.write_direct(&format!(
                "<div id=\"Menu_{}\" class=\"{}\"><a class=\"secNavLnk\" href=\"#\" aria-expanded=\"{}\" aria-label=\"{} {suffix}\">{}</a></div>",
                n.id,
                if on { "secNavBtn secSelected" } else { "secNavBtn" },
                on,
                n.title,
                n.title
            ));
        }
    }
    if level == 1 {
        cx.w.write_direct("</ul>");
    }
    Ok(())
}

// ---- pages ---------------------------------------------------------------------------------------------------------

/// The classes whose code behind exmail has ported (or that have none).
fn known_inherits(v: &str) -> bool {
    matches!(
        v,
        "Microsoft.Exchange.Management.ControlPanel._Default"
            | "Microsoft.Exchange.Management.ControlPanel.EcpContentPage"
            | super::vdirs::VIEW_PAGE
            | "Microsoft.Exchange.Management.ControlPanel.EcpPage"
            // `EcpSdoBaseContentPage : EcpContentPage` (a client script resource only)
            | "Microsoft.Exchange.Management.ControlPanel.EcpSdoBaseContentPage"
            | "Microsoft.Exchange.Management.ControlPanel.OrgSettingsContentPage"
            | "System.Web.UI.Page"
    )
}

/// Renders the page of a request: `/ecp/` and `*.aspx` directly, `*.slab` through `SlabHandler`.
#[cfg(test)]
pub fn render_page(env: &Env) -> Res<PageResult> {
    let page = render_page_for(env, super::browser::Browser::default())?;
    super::tests_uplevel::check(env, &page.html);
    Ok(page)
}

/// The page for the request's browser.
pub fn render_page_for(env: &Env, browser: super::browser::Browser) -> Res<PageResult> {
    let cfg = Config::new(env.client_dir);
    let app = cfg.app_settings();
    let rel = env.path.strip_prefix("/ecp/").or_else(|| env.path.strip_prefix("/ECP/")).unwrap_or("").to_owned();
    let lower = rel.to_ascii_lowercase();
    let is_slab = lower.ends_with(".slab");
    let file = if rel.is_empty() { "default.aspx".to_owned() } else if is_slab { format!("{}.ascx", &rel[..rel.len() - 5]) } else { rel.clone() };
    if file.contains("..") || (!is_slab && !lower.ends_with(".aspx") && !rel.is_empty()) {
        return unsupported("not a page");
    }
    if resolve(env.client_dir, &file).is_none_or(|p| !p.is_file()) {
        return unsupported(format!("file not found: {file}"));
    }
    let mut auto = 0u32;
    let mut masters = 1usize;
    let feature_options;
    let mut b = Builder { env, app: &app, nodes: 0, sheet_start: 7 };

    let (mut tree, content_page, title) = if is_slab {
        // SlabHandler: the user control in the master's content placeholder
        let slab = load_doc(env.client_dir, &file)?;
        if slab.kind != "control" {
            return unsupported("slab is not a user control");
        }
        let master = load_doc(env.client_dir, "CommonMaster.Master")?;
        let mut mt = b.build_doc(&master, "", &mut auto, 0)?;
        let mut options_slab = false;
        // the slab control: `SlabControl` (`Title`, `Roles`, `HelpId`... of the control directive)
        match slab.directive_attr("Control", "Inherits") {
            Some(
                "Microsoft.Exchange.Management.ControlPanel.WebControls.RecipientSlabControl"
                | "Microsoft.Exchange.Management.ControlPanel.WebControls.DistributionGroupsSlabControl"
                | "Microsoft.Exchange.Management.ControlPanel.SlabControl"
                | "Microsoft.Exchange.Management.ControlPanel.AdminRoleGroupsSlab",
            ) => {
                // an options slab of a plain `SlabControl` (`Organize/RetentionPolicyTags.ascx`)
                options_slab = slab.directive_attr("Control", "FeatureSet").is_some_and(|v| v.eq_ignore_ascii_case("Options"));
            }
            Some(i) if super::mailflow::slab_class(i) || super::connectors::slab_class(i) => {}
            Some(i) if super::delivery_pages::slab_class(i) => {
                options_slab = slab.directive_attr("Control", "FeatureSet").is_some_and(|v| v.eq_ignore_ascii_case("Options"));
            }
            Some(i) if super::options::slab_class(i) => {
                if env.roles.is_in_role("ExternalReplies") && !env.roles.is_in_role("Set-MailboxAutoReplyConfiguration?InternalMessage") {
                    return unsupported("AutomaticRepliesSlab for a user without the internal message role is not ported");
                }
                options_slab = true
            }
            Some(i) => return unsupported(format!("slab class {i} is not ported")),
            None => return unsupported("slab without a class"),
        }
        let mut sattrs = Vec::new();
        for (k, v) in slab.directive("Control").map(|a| a.as_slice()).unwrap_or(&[]) {
            if matches!(k.to_ascii_lowercase().as_str(), "language" | "inherits" | "autoeventwireup" | "codebehind") {
                continue;
            }
            if let Some(v) = b.resolve_value(v)? {
                sattrs.push((k.clone(), v));
            }
        }
        // `SlabControl.AccessibleToUser`: the slab's roles (comma separated, any of them)
        let no_access = sattrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("Roles")).is_some_and(|(_, r)| !env.roles.is_in_any_role(r));
        if no_access {
            sattrs.push(("NoAccess".to_owned(), "true".to_owned()));
        }
        let title = sattrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("Title")).map(|(_, v)| v.clone()).unwrap_or_default();
        feature_options = sattrs.iter().any(|(k, v)| k.eq_ignore_ascii_case("FeatureSet") && v.eq_ignore_ascii_case("Options"));
        let mut sa = 0;
        let mut kids = if no_access { Vec::new() } else { b.build_doc(&slab, "ResultPanePlaceHolder_ctl00_ctl02_ctl01_", &mut sa, 1)? };
        if !no_access {
            super::slabcode::on_load(env, slab.directive_attr("Control", "Inherits").unwrap_or(""), &sattrs, &mut kids)?;
        }
        if super::delivery_pages::slab_class(slab.directive_attr("Control", "Inherits").unwrap_or("")) {
            // the slab's own control wraps its content and carries the `FVAResource` (`delivery_pages::slab_on_load`)
            sattrs.retain(|(k, _)| !k.eq_ignore_ascii_case("FVAResource"));
        }
        let table = if options_slab {
            // an options slab (`SlabHandler` of a `FeatureSet=Options` control): the slab table of one row with the slab as its control
            super::options::slab_table_of(sattrs, kids)
        } else {
            Ctl { k: K::Ext("slab:table".into()), id: None, cid: "ResultPanePlaceHolder_ctl00".into(), attrs: sattrs, kids, visible: true }
        };
        let mut content = Ctl { k: K::Content, id: None, cid: String::new(), attrs: vec![("ContentPlaceHolderID".into(), "ResultPanePlaceHolder".into())], kids: vec![table], visible: true };
        content.id = None;
        merge_master(&mut mt, vec![content])?;
        // SlabHandler.BuildControl: `Page.Title = slab.Title` (the master replaces it when the sitemap has a node for the URL)
        (mt, true, title)
    } else {
        let doc = load_doc(env.client_dir, &file)?;
        if doc.kind != "page" {
            return unsupported("not a page");
        }
        if let Some(i) = doc.directive_attr("Page", "Inherits")
            && !known_inherits(i)
            && !is_base_form(i)
        {
            return unsupported(format!("code behind {i} is not ported"));
        }
        feature_options = doc.directive_attr("Page", "FeatureSet").is_some_and(|f| f.eq_ignore_ascii_case("Options"));
        let title = match doc.directive_attr("Page", "Title") {
            Some(t) => b.resolve_value(t)?.unwrap_or_default(),
            None => String::new(),
        };
        b.sheet_start = if doc.directive_attr("Page", "Inherits").is_some_and(is_base_form) { 7 } else { 0 };
        match doc.directive_attr("Page", "MasterPageFile") {
            Some(m) => {
                // master chain, innermost first: `EditMailboxMaster.Master` uses `CommonMaster.Master`
                // a path without `~/` is relative to the directory of the file that names it
                let rel_to = |from: &str, p: &str| -> String {
                    if p.starts_with("~/") || p.starts_with('/') {
                        p.trim_start_matches("~/").trim_start_matches('/').to_owned()
                    } else {
                        match from.rsplit_once('/') {
                            Some((d, _)) => format!("{d}/{p}"),
                            None => p.to_owned(),
                        }
                    }
                };
                let mut path = rel_to(&file, m);
                let mut chain = vec![load_doc(env.client_dir, &path)?];
                while let Some(next) = chain.last().and_then(|d| d.directive_attr("Master", "MasterPageFile")).map(str::to_owned) {
                    if chain.len() >= 4 {
                        return unsupported("master pages nested too deep");
                    }
                    path = rel_to(&path, &next);
                    chain.push(load_doc(env.client_dir, &path)?);
                }
                masters = chain.len();
                let mut mt = b.build_doc(&chain[chain.len() - 1], "", &mut auto, 0)?;
                for inner in chain.iter().rev().skip(1) {
                    let mut ia = 0;
                    let kids = b.build_doc(inner, "", &mut ia, 0)?;
                    merge_master(&mut mt, kids)?;
                }
                let mut ca = 0;
                let mut title = title;
                let kids = b.build_doc(&doc, "", &mut ca, 0)?;
                merge_master(&mut mt, kids)?;
                if let Some(i) = doc.directive_attr("Page", "Inherits").filter(|i| is_base_form(i)) {
                    // BaseForm.InjectDefaultLayoutControls: the content moves into the content panel of the frame
                    let mut attrs = vec![("Inherits".to_owned(), i.to_owned())];
                    for (k, v) in doc.directive("Page").map(|a| a.as_slice()).unwrap_or(&[]) {
                        if matches!(k.to_ascii_lowercase().as_str(), "caption" | "helpid" | "fvaresource" | "readonly" | "setinitialfocus" | "hidefieldvalidationassistant" | "showheader" | "convertertype" | "alwayscheckdataloss" | "commitbuttontext") && let Some(v) = b.resolve_value(v)? {
                            attrs.push((k.clone(), v));
                        }
                    }
                    if let Some(i) = doc.directive_attr("Page", "Inherits").filter(|i| super::pickers::is_form(i)) {
                        super::pickers::page_load(env, i, &mut attrs)?;
                    }
                    // The `helpid` of the query replaces the page's
                    if i == "Microsoft.Exchange.Management.ControlPanel.CommonSwitchPage" && let Some(help) = env.query_value("helpid").filter(|h| !h.is_empty()) {
                        attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("helpid"));
                        attrs.push(("HelpId".to_owned(), help));
                    }
                    super::codebehind::on_load(env, i, &mut mt, &mut attrs, &mut title)?;
                    inject_base_form(&mut mt, attrs)?;
                }
                if doc.directive_attr("Page", "Inherits") == Some(super::vdirs::VIEW_PAGE) {
                    super::vdirs::view_on_init(env, &mut mt)?;
                }
                // `NewTransportRulePage.OnLoad`
                if doc.directive_attr("Page", "Inherits") == Some("Microsoft.Exchange.Management.ControlPanel.NewTransportRulePage") {
                    super::rules_tr::new_rule_page_load(env, &mut mt, &mut title)?;
                }
                // `OrgSettingsContentPage : EcpSdoBaseContentPage` is a script control of the page (`OrgSettings.js`)
                if doc.directive_attr("Page", "Inherits") == Some("Microsoft.Exchange.Management.ControlPanel.EcpSdoBaseContentPage") {
                    mt.push(Ctl { k: K::Ext(super::dialog::SDO_PAGE.into()), id: None, cid: String::new(), attrs: Vec::new(), kids: Vec::new(), visible: true });
                }
                if doc.directive_attr("Page", "Inherits") == Some("Microsoft.Exchange.Management.ControlPanel.OrgSettingsContentPage") {
                    mt.push(Ctl { k: K::Ext(super::dialog::ORG_SETTINGS_PAGE.into()), id: None, cid: String::new(), attrs: Vec::new(), kids: Vec::new(), visible: true });
                }
                // `OrgSettingsPage : BaseForm` and its subclasses load the form's script from `OrgSettings.js`
                if matches!(doc.directive_attr("Page", "Inherits"), Some("Microsoft.Exchange.Management.ControlPanel.OrgSettingsPage" | "Microsoft.Exchange.Management.ControlPanel.CommonSwitchPage" | "Microsoft.Exchange.Management.ControlPanel.NewDistributionGroup")) {
                    mt.push(Ctl { k: K::Ext(super::dialog::ORG_SETTINGS_FORM.into()), id: None, cid: String::new(), attrs: Vec::new(), kids: Vec::new(), visible: true });
                }
                (mt, true, title)
            }
            None => (b.build_doc(&doc, "", &mut auto, 0)?, false, title),
        }
    };

    let is_default = file.eq_ignore_ascii_case("default.aspx");
    let mut page = if is_default {
        let mut root = Ctl { k: K::Content, id: None, cid: String::new(), attrs: vec![], kids: std::mem::take(&mut tree), visible: true };
        let st = default_on_load(env, &cfg, &mut root)?;
        tree = std::mem::take(&mut root.kids);
        st
    } else {
        PageState { options_theme: feature_options, display_name: if feature_options { env.user_name.to_owned() } else { String::new() }, ..PageState::default() }
    };

    let mut page_title = title;
    if content_page {
        // CommonMaster.OnLoad
        let (role, t) = master_load(env, &cfg, &page_title)?;
        page.master_role = role;
        if let Some(t) = t {
            page_title = t;
        }
    }
    let mut cx = Ctx {
        env,
        app: &app,
        w: Writer::for_browser(browser.uplevel),
        startup: Vec::new(),
        submit: Vec::new(),
        validators: Vec::new(),
        post_back: false,
        web_forms: false,
        extra_scripts: Vec::new(),
        css_files: Vec::new(),
        has_validators: false,
        page,
        title: page_title,
        no_cache: false,
        content_page,
        generator: if is_default { Some("B97B4E27".to_owned()) } else { None },
        modal_seen: false,
        drop_xfo: false,
        progress: false,
        name_prefix: if content_page { "ctl00$".repeat(masters) } else { String::new() },
        form_attrs: Vec::new(),
        sheet_own: None,
        browser,
        code_eum: None,
        code_skip: Vec::new(),
        combine: Vec::new(),
        disabled: 0,
    };
    super::dialog::prepare(&mut cx, &tree)?;
    super::options::prepare(&mut cx, &tree);
    render_all(&mut cx, &tree)?;
    Ok(PageResult { html: cx.w.finish(), no_cache: cx.no_cache, drop_frame_options: cx.drop_xfo })
}

/// The pages whose code behind is `BaseForm` (`OrgSettingsPage : BaseForm`).
fn is_base_form(i: &str) -> bool {
    super::pickers::is_form(i) || matches!(i, "Microsoft.Exchange.Management.ControlPanel.OrgSettingsPage" | "Microsoft.Exchange.Management.ControlPanel.CommonSwitchPage" | "Microsoft.Exchange.Management.ControlPanel.BaseForm" | "Microsoft.Exchange.Management.ControlPanel.NewTransportRulePage" | "Microsoft.Exchange.Management.ControlPanel.EcpWizardForm" | "Microsoft.Exchange.Management.ControlPanel.NewRemoteDomain" | "Microsoft.Exchange.Management.ControlPanel.NewDistributionGroup" | "Microsoft.Exchange.Management.ControlPanel.ViewDistributionGroup" | "Microsoft.Exchange.Management.ControlPanel.NewRetentionPolicyTag" | "Microsoft.Exchange.Management.ControlPanel.DeliveryReportPage")
}

/// `BaseForm.InjectDefaultLayoutControls`: the controls of the master's content placeholder go into the content panel, the frame
/// (caption, bookmarks, content panel, buttons) takes their place.
fn inject_base_form(tree: &mut [Ctl], attrs: Vec<(String, String)>) -> Res<()> {
    fn walk(c: &mut Ctl, attrs: &mut Option<Vec<(String, String)>>) {
        if c.k == K::Placeholder && c.id.as_deref() == Some(super::dialog::PLACEHOLDER) {
            if let Some(a) = attrs.take() {
                let kids = std::mem::take(&mut c.kids);
                c.kids = vec![Ctl { k: K::Ext(super::dialog::BASEFORM.into()), id: None, cid: String::new(), attrs: a, kids, visible: true }];
            }
            return;
        }
        for k in &mut c.kids {
            walk(k, attrs);
        }
    }
    let mut a = Some(attrs);
    for c in tree.iter_mut() {
        walk(c, &mut a);
    }
    if a.is_some() {
        return unsupported("the master has no content placeholder for the page frame");
    }
    Ok(())
}

/// `CommonMaster.OnLoad`: the role of the page and its title (`{0} - Microsoft Exchange` of the top level node).
fn master_load(env: &Env, cfg: &Config, title: &str) -> Res<(String, Option<String>)> {
    let tree = create_nav_tree(env, cfg).ok();
    let path = env.path.to_ascii_lowercase();
    if let Some(t) = &tree {
        // path of nodes from the root to the node of the request
        fn find<'a>(n: &'a NavNode, path: &str, trail: &mut Vec<&'a NavNode>) -> bool {
            trail.push(n);
            if n.url.to_ascii_lowercase() == path {
                return true;
            }
            if n.children.iter().any(|c| find(c, path, trail)) {
                return true;
            }
            trail.pop();
            false
        }
        let mut trail = Vec::new();
        if find(t, &path, &mut trail) && trail.len() > 1 {
            let node = trail[trail.len() - 1];
            // the ancestor just below the root names the format
            let top = trail[1];
            let out = top.format.as_ref().map(|f| f.replace("{0}", &node.title));
            return Ok(("application".to_owned(), out.or_else(|| Some(node.title.clone()))));
        }
    }
    Ok(("document".to_owned(), (!title.is_empty()).then(|| title.to_owned())))
}

#[allow(dead_code)]
fn unused(_: HashMap<String, String>) {}
