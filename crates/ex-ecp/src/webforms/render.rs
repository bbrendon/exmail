//! Rendering of the control tree: the page, the form with its hidden fields and script references, and the generic
//! `asp:` controls.

use super::code;
use super::ecp;
use super::engine::{Ctl, Env, K, Res, add_markup_attrs, encode_text, text_of};
use super::shell::PageState;
use super::writer::Writer;
use std::collections::HashMap;

pub struct Ctx<'a> {
    pub env: &'a Env<'a>,
    pub app: &'a HashMap<String, String>,
    pub w: Writer,
    /// `Sys.Application.add_init` blocks, in registration order.
    pub startup: Vec<String>,
    /// Scripts the controls on the page need besides the always present ones.
    pub extra_scripts: Vec<&'static str>,
    /// The page has a validator control: a `LinkButton` posts back with `WebForm_DoPostBackWithOptions` (`Page.GetValidators`).
    pub has_validators: bool,
    pub page: PageState,
    pub title: String,
    pub no_cache: bool,
    /// A content page (master): the form carries `ecpCanary` and an empty `__VIEWSTATE`.
    pub content_page: bool,
    pub generator: Option<String>,
    pub modal_seen: bool,
    /// `Util.RenderXDomainChecker` removed `X-Frame-Options`.
    pub drop_xfo: bool,
    /// `Util.RequireUpdateProgressPopUp`: the page needs the progress pop-up at the end of the form.
    pub progress: bool,
    /// `CommonMaster.AddCssFiles`: style sheets controls ask for besides the main one.
    pub css_files: Vec<&'static str>,
    /// `UniqueID` prefix of the controls of a content page: one `ctl00$` per master.
    pub name_prefix: String,
    /// Attributes of the form besides the ones of the markup (`DataContextProvider`: `data-type`, `vm-*`).
    pub form_attrs: Vec<(String, String)>,
    /// The same for a `PropertyPageSheet` of a page without a `BaseForm` (`EcpContentPage`): `(client id of the sheet, attributes)`, written on the sheet.
    pub sheet_own: Option<(String, Vec<(String, String)>)>,
    /// `Request.Browser`: which of ASP.NET's two renderings the request gets, and what the control panel's own checks see.
    pub browser: super::browser::Browser,
    /// The form's submit statements (`early`, key, statement), written for uplevel browsers.
    pub submit: Vec<(bool, String, String)>,
    /// The validators rendered.
    pub validators: Vec<super::uplevel::Validator>,
    /// `Page.RegisterPostBackScript` / `RegisterWebFormsScript` were called by a control.
    pub post_back: bool,
    pub web_forms: bool,
    /// The page's code blocks with a condition (`code::stmt`): the value of `isEUMEditable` and, per open `if` block, whether it is skipped.
    pub code_eum: Option<bool>,
    pub code_skip: Vec<bool>,
    /// `ToolkitScriptManager.CombineScript(name)`: resource scripts of the page (`js.axd?resources=<name>`).
    pub combine: Vec<String>,
    /// Disabled panels being rendered: `Control.IsEnabled` is false for everything below one (`WebControl.AddAttributesToRender`).
    pub disabled: u32,
}

impl Ctx<'_> {
    /// `LoginUtil.CheckUrlAccess`: URL authorization of `url` (relative to the directory of the request) for the user.
    pub fn url_access(&self, url: &str) -> bool {
        let path = url.split(['?', '#']).next().unwrap_or("");
        let dir = self.env.path.strip_prefix("/ecp/").or_else(|| self.env.path.strip_prefix("/ECP/")).unwrap_or("");
        let mut segs: Vec<&str> = if path.starts_with('/') || path.starts_with('~') { Vec::new() } else { dir.split('/').collect() };
        segs.pop(); // the file of the request
        for s in path.trim_start_matches("~/").trim_start_matches("/ecp/").trim_start_matches('/').split('/') {
            match s {
                "" | "." => {}
                ".." => {
                    if segs.pop().is_none() {
                        return false;
                    }
                }
                s => segs.push(s),
            }
        }
        super::authz::Config::new(self.env.client_dir).url_allowed(self.env.roles, &segs.join("/"))
    }

    /// `ThemeResource.GetThemeResource(page, name)`.
    pub fn theme(&self, name: &str) -> String {
        format!("/ecp/{}/themes/{}/{}", self.env.build, if self.page.options_theme { "options" } else { "default" }, name.to_ascii_lowercase())
    }
}

/// Is a control of one of these tags (`ecp:...`) in the tree?
pub(super) fn contains_tag(c: &Ctl, tags: &[&str]) -> bool {
    contains(c, &|k| matches!(k, K::Ext(t) if tags.contains(&t.as_str())))
}

fn contains_attr(c: &Ctl, name: &str, value: &str) -> bool {
    c.attr(name) == Some(value) || c.kids.iter().any(|k| contains_attr(k, name, value))
}

fn contains(c: &Ctl, f: &dyn Fn(&K) -> bool) -> bool {
    f(&c.k) || c.kids.iter().any(|k| contains(k, f))
}

pub fn render_all(cx: &mut Ctx, tree: &[Ctl]) -> Res<()> {
    // scripts: `Navigation.js` for the navigation controls
    let needs_nav = tree.iter().any(|c| contains(c, &|k| matches!(k, K::Navigation | K::DropDownButton | K::NavHelp)));
    if needs_nav {
        cx.extra_scripts.push("navigation.js");
    }
    if tree.iter().any(|c| contains(c, &|k| matches!(k, K::Ext(t) if t == "ecp:numericinputextender"))) && !cx.extra_scripts.contains(&"rules.js") {
        cx.extra_scripts.push("rules.js");
    }
    if tree.iter().any(|c| contains(c, &|k| matches!(k, K::Ext(t) if t == "ecp:sdopropertysheet"))) && !cx.extra_scripts.contains(&"wizardproperties.js") {
        cx.extra_scripts.push("wizardproperties.js");
    }
    if tree.iter().any(|c| matches!(&c.k, K::Ext(t) if t == super::dialog::ORG_SETTINGS_PAGE || t == super::dialog::ORG_SETTINGS_FORM)) && !cx.extra_scripts.contains(&"orgsettings.js") {
        cx.extra_scripts.push("orgsettings.js");
    }
    cx.has_validators = tree.iter().any(|c| contains(c, &|k| matches!(k, K::Ext(t) if t.ends_with("validator"))));
    for c in tree {
        render(cx, c)?;
    }
    Ok(())
}

fn render_title(cx: &mut Ctx, kids: &[Ctl]) {
    cx.w.html_control_begin("title", true);
    cx.w.write_line();
    cx.w.indent(1);
    let t = if cx.title.is_empty() { kids.iter().filter_map(|k| if let K::Text(t) = &k.k { Some(t.clone()) } else { None }).collect::<String>() } else { cx.title.clone() };
    let t = t.trim().to_owned();
    if !t.is_empty() {
        cx.w.write(&encode_text(&t));
    }
    cx.w.write_line();
    cx.w.indent(-1);
    cx.w.write("</title>");
}

fn render_kids(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    for k in &c.kids {
        render(cx, k)?;
    }
    Ok(())
}

fn hidden(c: &Ctl) -> bool {
    !c.visible || c.attr("Visible").is_some_and(|v| v.eq_ignore_ascii_case("false"))
}

pub fn render(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    if hidden(c) {
        return Ok(());
    }
    // inside the skipped branch of a code block's `if`: only the code blocks that close or flip it run
    if cx.code_skip.last() == Some(&true) && !matches!(c.k, K::Code(..)) {
        return Ok(());
    }
    match &c.k {
        K::Text(t) => cx.w.write(t),
        K::Code(kind, body) => code::eval(cx, *kind, body)?,
        K::Head => {
            if let Some(id) = &c.id {
                cx.w.add_attr("id", id);
            }
            cx.w.html_control_begin("head", true);
            render_kids(cx, c)?;
            // ASP.NET `HtmlHead.RenderChildren`: a head without a `<title>` of its own gets one (`myorg.aspx`; lab)
            if !c.kids.iter().any(|k| matches!(k.k, K::Title)) {
                render_title(cx, &[]);
            }
            cx.w.write("</head>");
        }
        K::Meta => {
            add_markup_attrs(&mut cx.w, c, &[]);
            cx.w.html_control_begin("meta", false);
        }
        K::Title => render_title(cx, &c.kids),
        K::Form => render_form(cx, c)?,
        K::Panel => {
            if c.id.is_some() {
                cx.w.add_attr("id", &c.cid);
            }
            // ASP.NET `WebControl.RenderBeginTag`: a disabled control gets `DisabledCssClass` ("aspNetDisabled") in front of its class
            let disabled = c.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false"));
            match (disabled, c.attr("CssClass")) {
                (true, Some(cl)) => cx.w.add_attr("class", &format!("aspNetDisabled {cl}")),
                (true, None) => cx.w.add_attr("class", "aspNetDisabled"),
                (false, Some(cl)) => cx.w.add_attr("class", cl),
                (false, None) => {}
            }
            add_markup_attrs(&mut cx.w, c, &["id", "enabled"]);
            cx.w.render_begin_tag("div");
            cx.disabled += u32::from(disabled);
            let r = render_kids(cx, c);
            cx.disabled -= u32::from(disabled);
            r?;
            cx.w.render_end_tag();
        }
        K::Literal => cx.w.write(&text_of(c)),
        K::Label => {
            // ASP.NET `Label` with `AssociatedControlID` renders a `label` with `for` first.
            let assoc = c.attr("AssociatedControlID").map(|a| format!("{}{a}", c.cid.strip_suffix(c.id.as_deref().unwrap_or("\u{0}")).unwrap_or("")));
            if let Some(a) = &assoc {
                cx.w.add_attr("for", a);
            }
            if c.id.is_some() {
                cx.w.add_attr("id", &c.cid);
            }
            // WebControl.RenderBeginTag: a disabled label (`Enabled=false`, `Util.MakeControlRbacDisabled`) gets `aspNetDisabled` in front of its class
            let disabled = c.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false"));
            match (disabled, c.attr("CssClass")) {
                (true, Some(cl)) => cx.w.add_attr("class", &format!("aspNetDisabled {cl}")),
                (true, None) => cx.w.add_attr("class", "aspNetDisabled"),
                (false, Some(cl)) => cx.w.add_attr("class", cl),
                (false, None) => {}
            }
            add_markup_attrs(&mut cx.w, c, &["associatedcontrolid", "enabled"]);
            cx.w.render_begin_tag(if assoc.is_some() { "label" } else { "span" });
            let mut text = text_of(c);
            if c.attr("RequiredField").is_some_and(|v| !v.is_empty()) {
                text = format!("{}{text}", cx.env.string("ClientStrings", "RequiredFieldIndicator")?);
            }
            cx.w.write(&encode_text(&text));
            render_kids(cx, c)?;
            cx.w.render_end_tag();
        }
        K::HyperLink => {
            if c.id.is_some() {
                cx.w.add_attr("id", &c.cid);
            }
            if let Some(cl) = c.attr("CssClass") {
                cx.w.add_attr("class", cl);
            }
            // ASP.NET `HyperLink.AddAttributesToRender`: `NavigateUrl` is the `href`
            if let Some(u) = c.attr("NavigateUrl") {
                cx.w.add_attr("href", u);
            }
            add_markup_attrs(&mut cx.w, c, &["navigateurl"]);
            cx.w.render_begin_tag("a");
            if c.kids.is_empty() {
                cx.w.write(&text_of(c));
            } else {
                render_kids(cx, c)?;
            }
            cx.w.render_end_tag();
        }
        K::TextBox => {
            let name = uid_in(cx, c);
            let multi = c.attr("TextMode").is_some_and(|m| m.eq_ignore_ascii_case("multiline"));
            cx.w.add_attr("name", &name);
            if multi {
                cx.w.add_attr("rows", c.attr("rows").unwrap_or("2"));
                cx.w.add_attr("cols", c.attr("cols").unwrap_or("20"));
            } else {
                let password = c.attr("TextMode").is_some_and(|m| m.eq_ignore_ascii_case("password"));
                // a `type` in the markup replaces the control's own one and keeps its place among the markup attributes (lab `AddEmaiLAddress.aspx`)
                if password || c.attr("type").is_none() {
                    cx.w.add_attr("type", if password { "password" } else { "text" });
                }
                // ASP.NET `TextBox.AddAttributesToRender`: `value` (the `Text`) and `maxlength` follow `type`
                if let Some(t) = c.attr("Text").filter(|t| !t.is_empty()) {
                    cx.w.add_attr("value", t);
                }
                if let Some(n) = c.attr("MaxLength").and_then(|m| m.trim().parse::<i32>().ok()).filter(|n| *n > 0) {
                    cx.w.add_attr("maxlength", &n.to_string());
                }
                if c.attr("ReadOnly").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
                    cx.w.add_attr("readonly", "readonly");
                }
            }
            if cx.disabled > 0 || c.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
                cx.w.add_attr("disabled", "disabled");
            }
            cx.w.add_attr("id", &c.cid);
            if let Some(cl) = c.attr("CssClass") {
                cx.w.add_attr("class", cl);
            }
            if c.attr("style").is_none()
                && let Some(b) = c.attr("BorderStyle").filter(|b| !b.is_empty())
            {
                cx.w.add_style_up("border-style", &super::writer::encode_attr(b));
            }
            // `WebControl.Width` is a style property: written for an uplevel browser only (lab `EditCustomAttributes.aspx`, `ADAttribute.aspx`)
            if cx.browser.uplevel
                && c.attr("style").is_none()
                && let Some(width) = c.attr("width").filter(|w| !w.is_empty())
            {
                cx.w.add_style("width", width);
            }
            add_markup_attrs(&mut cx.w, c, &["id", "rows", "cols", "textmode", "readonly", "maxlength", "enabled", "borderstyle", "width"]);
            if multi {
                cx.w.render_begin_tag("textarea");
                cx.w.write("&#13;&#10;");
                cx.w.render_end_tag();
            } else {
                cx.w.render_begin_tag("input");
                cx.w.render_end_tag();
            }
        }
        K::CheckBox => {
            // ASP.NET `CheckBox.Render`: attributes (other than `onclick`/`value`), a style or a tool tip go to a wrapping `span` without
            // id; `onclick` stays on the input. Lab: `EditMailbox.aspx` (`data-control`, `data-checked` on the span).
            let own = |k: &str| matches!(k.to_ascii_lowercase().as_str(), "id" | "text" | "checked" | "onclick" | "value" | "cssclass" | "runat" | "autopostback" | "textalign" | "enabled" | "visible");
            let span_attrs: Vec<&(String, String)> = c.attrs.iter().filter(|(k, _)| !k.contains('\u{0}') && !own(k)).collect();
            let disabled = c.attr("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("false"));
            let wrap = !span_attrs.is_empty() || c.attr("CssClass").is_some() || disabled;
            if wrap {
                match (c.attr("CssClass"), disabled) {
                    // ASP.NET `WebControl.AddAttributesToRender`: `DisabledCssClass` then `CssClass`
                    (Some(cl), true) => cx.w.add_attr("class", &format!("aspNetDisabled {cl}")),
                    (Some(cl), false) => cx.w.add_attr("class", cl),
                    (None, true) => cx.w.add_attr("class", "aspNetDisabled"),
                    (None, false) => {}
                }
                let mut style = None;
                for (k, v) in span_attrs {
                    if k.eq_ignore_ascii_case("style") {
                        style = Some(v.clone());
                    } else {
                        cx.w.add_attr(k, v);
                    }
                }
                if let Some(st) = style {
                    cx.w.add_attr_raw("style", &st);
                }
                cx.w.render_begin_tag("span");
            }
            cx.w.add_attr("id", &c.cid);
            cx.w.add_attr("type", "checkbox");
            cx.w.add_attr("name", &uid_in(cx, c));
            if c.attr("checked").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
                cx.w.add_attr("checked", "checked");
            }
            if disabled || cx.disabled > 0 {
                cx.w.add_attr("disabled", "disabled");
            }
            if let Some(oc) = c.attr("onclick") {
                cx.w.add_attr("onclick", oc);
            }
            if !wrap {
                add_markup_attrs(&mut cx.w, c, &["id", "checked", "onclick"]);
            }
            cx.w.render_begin_tag("input");
            cx.w.render_end_tag();
            // ASP.NET `CheckBox.Render`: the label only when `Text` is not empty
            let label = text_of(c);
            if !label.is_empty() {
                cx.w.add_attr("for", &c.cid);
                cx.w.render_begin_tag("label");
                // written as is (lab: an apostrophe stays); the text is the operator's own resource
                cx.w.write(&label);
                cx.w.render_end_tag();
            }
            if wrap {
                cx.w.render_end_tag();
            }
        }
        K::Button => {
            cx.w.add_attr("type", "submit");
            cx.w.add_attr("name", &uid_in(cx, c));
            cx.w.add_attr("value", &text_of(c));
            if let Some(oc) = c.attr("OnClientClick") {
                cx.w.add_attr("onclick", oc);
            }
            cx.w.add_attr("id", &c.cid);
            if let Some(cl) = c.attr("CssClass") {
                cx.w.add_attr("class", cl);
            }
            add_markup_attrs(&mut cx.w, c, &["id", "onclientclick"]);
            cx.w.render_begin_tag("input");
            cx.w.render_end_tag();
        }
        K::HiddenField => {
            cx.w.add_attr("type", "hidden");
            cx.w.add_attr("name", &uid_in(cx, c));
            cx.w.add_attr("id", &c.cid);
            if let Some(v) = c.attr("Value") {
                cx.w.add_attr("value", v);
            }
            cx.w.render_begin_tag("input");
            cx.w.render_end_tag();
        }
        K::ThemedImage => {
            if c.id.is_some() {
                cx.w.add_attr("id", &c.cid);
            }
            if let Some(t) = c.attr("ToolTip") {
                cx.w.add_attr("title", t);
            }
            add_markup_attrs(&mut cx.w, c, &["id", "tooltip", "filename"]);
            let f = c.attr("FileName").unwrap_or("");
            cx.w.add_attr_raw("src", &cx.theme(f));
            cx.w.render_begin_tag("img");
            cx.w.render_end_tag();
        }
        K::Placeholder | K::Content | K::User => render_kids(cx, c)?,
        K::ScriptManager => {}
        K::Ext(t) if super::options::known(t) => super::options::render(cx, c, t)?,
        K::Ext(t) if super::perm::known(t) => super::perm::render(cx, c, t)?,
        K::Ext(t) if super::inboxrules_ui::known(t) => super::inboxrules_ui::render(cx, c, t)?,
        K::Ext(t) if super::rules::known(t) => super::rules::render(cx, c, t)?,
        K::Ext(t) if super::walkctl::known(t) => super::walkctl::render(cx, c, t)?,
        K::Ext(t) if super::morectl::known(t) => super::morectl::render(cx, c, t)?,
        K::Ext(t) if super::dockpanel::known(t) => super::dockpanel::render(cx, c, t)?,
        K::Ext(t) if super::pickers::known(t) => super::pickers::render(cx, c, t)?,
        K::Ext(t) if super::delivery_pages::known(t) => super::delivery_pages::render(cx, c, t)?,
        K::Ext(t) if super::dialog::known(t) => super::dialog::render(cx, c, t)?,
        K::Ext(t) => super::slab::render(cx, c, t)?,
        K::EcpProfile
        | K::ModalDialog
        | K::ModalPopup
        | K::EcpApplication
        | K::DropDownButton
        | K::NavHelp
        | K::Navigation
        | K::CmdLog
        | K::PerfMonitor => ecp::render(cx, c)?,
    }
    Ok(())
}

/// `Control.UniqueID` on a page: the masters' naming containers (`ctl00$`) in front of the container ids joined by `$`.
pub fn uid_in(cx: &Ctx, c: &Ctl) -> String {
    format!("{}{}", cx.name_prefix, uid(c))
}

/// The `name` of a control: naming containers joined by `$`.
pub fn uid(c: &Ctl) -> String {
    // `cid` is `container_container_id`; container ids of the control panel contain no underscore
    let id = c.id.clone().unwrap_or_default();
    match c.cid.strip_suffix(&id) {
        Some(prefix) => format!("{}{}", prefix.replace('_', "$"), id),
        None => c.cid.clone(),
    }
}

/// `HtmlForm` and `Page.BeginFormRender`/`EndFormRender`: hidden fields, script references, the control tree, the startup script.
fn render_form(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let file = cx.env.path.rsplit('/').next().unwrap_or("");
    let query = if cx.env.query.is_empty() { String::new() } else { format!("?{}", cx.env.query) };
    cx.w.add_attr("method", "post");
    cx.w.add_attr("action", &format!("./{file}{query}"));
    cx.w.add_attr("id", &c.cid);
    add_markup_attrs(&mut cx.w, c, &["id", "runat"]);
    for (k, v) in &cx.form_attrs.clone() {
        cx.w.add_attr(k, v);
    }
    let tag_at = cx.w.len();
    cx.w.html_control_begin("form", true);
    // where `onsubmit` goes (`HtmlForm.RenderAttributes`: after `action`), known once the controls have registered
    let submit_at = cx.w.since(tag_at).find(" id=\"").map(|i| tag_at + i);
    let up = cx.browser.uplevel;
    let mut head = String::from("\r\n");
    if up {
        head.push_str("<div class=\"aspNetHidden\">\r\n");
    }
    if cx.content_page {
        head.push_str(&format!("<input type=\"hidden\" name=\"ecpCanary\" id=\"ecpCanary\" value=\"{}\" />\r\n", super::writer::encode_attr(cx.env.canary)));
        head.push_str("<input type=\"hidden\" name=\"__VIEWSTATE\" id=\"__VIEWSTATE\" value=\"\" />\r\n");
    } else {
        head.push_str(&format!("<input type=\"hidden\" name=\"__VIEWSTATE\" id=\"__VIEWSTATE\" value=\"{}\" />\r\n", view_state(cx.env)));
    }
    // `__EVENTTARGET` and `__EVENTARGUMENT` go before the view state, the postback script after the block
    let event_at = head.rfind("<input type=\"hidden\" name=\"__VIEWSTATE\"").unwrap_or(head.len());
    if up {
        head.push_str("</div>\r\n");
    }
    let script_at = head.len();
    head.push_str("\r\n\r\n");
    let mut first_script = head.len();
    let has_sm = c.kids.iter().any(|k| k.k == K::ScriptManager);
    if has_sm {
        let base = format!("/ecp/{}/scripts/", cx.env.build);
        // `ToolkitScriptManager.CombineScript(resource)`: the page's resource scripts follow the framework script
        let mut rest: Vec<&str> = vec!["flurry.js", "jquery.js", "ajaxcontroltoolkit.js", "common.js", "list.js"];
        // a `ScriptManagerProxy` reference (`mailflow::pre_scripts`) changes the order of the framework scripts
        if cx.extra_scripts.contains(&"toolkit-first") {
            rest = vec!["flurry.js", "ajaxcontroltoolkit.js", "jquery.js", "common.js", "list.js"];
        }
        // a page without a list view does not load `list.js` (lab: the empty `MessageTrace.slab`)
        if cx.extra_scripts.contains(&"no-list") {
            rest.retain(|s| *s != "list.js");
        }
        rest.extend(cx.extra_scripts.iter().copied().filter(|s| !matches!(*s, "toolkit-first" | "no-list")));
        // `Rules.js` is registered after `WizardProperties.js` whatever the order of the controls (lab: `JournalRules.slab`)
        if let (Some(r), Some(w)) = (rest.iter().position(|s| *s == "rules.js"), rest.iter().position(|s| *s == "wizardproperties.js"))
            && r < w
        {
            rest.swap(r, w);
        }
        // `OrgSettings.js` follows `WizardProperties.js`, which it builds on (lab: `Servers.slab`, `Databases.aspx`)
        if let (Some(o), Some(w)) = (rest.iter().position(|s| *s == "orgsettings.js"), rest.iter().position(|s| *s == "wizardproperties.js"))
            && o < w
        {
            let script = rest.remove(o);
            rest.insert(w, script);
        }
        // Loading `common.js` again redefines the client's classes.
        let mut seen = std::collections::HashSet::new();
        rest.retain(|s| seen.insert(*s));
        let combine: Vec<String> = cx.combine.clone();
        first_script = head.len();
        head.push_str(&format!("<script src=\"{base}microsoftajax.js\" type=\"text/javascript\"></script>\r\n"));
        for r in &combine {
            head.push_str(&format!("<script src=\"{base}js.axd?resources={r}&amp;v={}&amp;c={}\" type=\"text/javascript\"></script>\r\n", cx.env.build, cx.env.culture));
        }
        for n in rest {
            head.push_str(&format!("<script src=\"{base}{n}\" type=\"text/javascript\"></script>\r\n"));
        }
        head.push_str(&format!("<script src=\"{base}js.axd?resources=Common&amp;v={}&amp;c={}\" type=\"text/javascript\"></script>\r\n", cx.env.build, cx.env.culture));
        // The `OWA` client resource of `OwaOptions.js` (`ScriptResource`) follows the common one (lab: `Password.aspx`)
        if cx.extra_scripts.contains(&"owa.js") {
            head.push_str(&format!("<script src=\"{base}js.axd?resources=OWA&amp;v={}&amp;c={}\" type=\"text/javascript\"></script>\r\n", cx.env.build, cx.env.culture));
        }
    }
    if cx.generator.is_none() && has_sm && head.ends_with("\r\n") {
        // lab (`Mailboxes.slab`): without the generator field the line break after the last script belongs to the master's literal
        head.truncate(head.len() - 2);
    }
    let head_at = cx.w.len();
    cx.w.write_direct(&head);
    let scripts_end = cx.w.len();
    if let Some(g) = &cx.generator {
        let field = format!("<input type=\"hidden\" name=\"__VIEWSTATEGENERATOR\" id=\"__VIEWSTATEGENERATOR\" value=\"{g}\" />");
        if up {
            cx.w.write_direct(&format!("<div class=\"aspNetHidden\">\r\n\r\n\t{field}\r\n</div>"));
        } else {
            cx.w.write_direct(&field);
        }
    }
    render_kids(cx, c)?;
    if cx.progress {
        ecp::progress_popup(cx)?;
    } else if cx.content_page && !cx.startup.is_empty() {
        // lab (`ViewRecipientDetails.aspx`, no progress pop-up): the line break that follows the pop-up's place stays
        cx.w.write_direct("\r\n");
    }
    // uplevel: what `Page.EndFormRender` writes before the startup scripts, and the places taken above
    if up {
        let base = format!("/ecp/{}/scripts/", cx.env.build);
        let web_forms = cx.web_forms.then(|| format!("{base}WebForms.js"));
        let end = super::uplevel::form_end(&cx.validators, web_forms.as_deref());
        if !end.is_empty() {
            // before the line break the startup scripts begin with
            let at = if cx.w.since(0).ends_with("\r\n") { cx.w.len() - 2 } else { cx.w.len() };
            cx.w.insert(at, &end);
        }
        // last place first, so that the earlier ones stay where they are
        let submit = super::uplevel::on_submit_script(&cx.submit, cx.content_page);
        if let Some(s) = &submit {
            cx.w.insert(scripts_end, s);
        }
        if !cx.validators.is_empty() {
            cx.w.insert(head_at + first_script, &format!("<script src=\"{base}WebUIValidation.js\" type=\"text/javascript\"></script>\r\n"));
        }
        if cx.post_back {
            cx.w.insert(head_at + script_at, super::uplevel::POST_BACK);
            cx.w.insert(
                head_at + event_at,
                "<input type=\"hidden\" name=\"__EVENTTARGET\" id=\"__EVENTTARGET\" value=\"\" />\r\n<input type=\"hidden\" name=\"__EVENTARGUMENT\" id=\"__EVENTARGUMENT\" value=\"\" />\r\n",
            );
        }
        if submit.is_some()
            && let Some(at) = submit_at
        {
            cx.w.insert(at, " onsubmit=\"javascript:return WebForm_OnSubmit();\"");
        }
    }
    if !cx.startup.is_empty() || !cx.validators.is_empty() {
        let mut s = String::from("\r\n<script type=\"text/javascript\">\r\n//<![CDATA[\r\n");
        if cx.content_page && !contains_attr(c, "Inherits", "Microsoft.Exchange.Management.ControlPanel.DeliveryReportPage") {
            s.push_str("ContentPageUtil.HideLoadingGif();");
        }
        if !cx.validators.is_empty() {
            s.push_str(super::uplevel::VALIDATOR_STARTUP);
        }
        for b in &cx.startup {
            s.push_str(b);
        }
        s.push_str("//]]>\r\n</script>\r\n");
        cx.w.write_direct(&s);
    }
    cx.w.write_direct("</form>");
    Ok(())
}

/// An opaque `__VIEWSTATE` value of the length the lab's data protection produces; the client never reads it.
fn view_state(env: &Env) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let r = (env.random)(180);
    let mut s = String::from("CfDJ8");
    for b in r {
        s.push(B64[(b & 63) as usize] as char);
    }
    s
}
