//! The control panel's own controls (`Microsoft.Exchange.Management.ControlPanel.WebControls`): the script controls and
//! their `$create` descriptors, `ModalDialog`, `DropDownButton` with `ToolBar`/`ContextMenu`, `NavigationHelpControl`,
//! `Navigation`, `EcpProfile`, `EcpApplication`, `CmdLogCtrl`.

use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::render::Ctx;
use std::collections::BTreeMap;

/// `ScriptComponentDescriptor`: properties sorted by name (ordinal), values already JSON/JavaScript.
#[derive(Default)]
pub struct Desc {
    props: BTreeMap<String, String>,
    refs: BTreeMap<String, String>,
    events: BTreeMap<String, String>,
}

impl Desc {
    pub fn str(&mut self, k: &str, v: &str) {
        self.props.insert(k.to_owned(), js_json(v));
    }
    pub fn str_nonempty(&mut self, k: &str, v: &str) {
        if !v.is_empty() {
            self.str(k, v);
        }
    }
    pub fn raw(&mut self, k: &str, v: impl Into<String>) {
        self.props.insert(k.to_owned(), v.into());
    }
    pub fn bool(&mut self, k: &str, v: bool) {
        self.raw(k, if v { "true" } else { "false" });
    }
    /// A client event handler (`ScriptComponentDescriptor.AddEvent`): the third argument of `$create`.
    pub fn event(&mut self, k: &str, handler: &str) {
        self.events.insert(k.to_owned(), handler.to_owned());
    }
    pub fn component(&mut self, k: &str, id: &str) {
        self.refs.insert(k.to_owned(), js_json(id));
    }
}

/// `JavaScriptSerializer` string: `"` `\` and control characters escaped, `'` `<` `>` as `\u00XX`.
pub fn js_json(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\u{8}' => o.push_str("\\b"),
            '\u{c}' => o.push_str("\\f"),
            '\'' | '<' | '>' | '&' => o.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// `HttpUtility.JavaScriptStringEncode` (no quotes).
pub fn js_encode(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\u{8}' => o.push_str("\\b"),
            '\u{c}' => o.push_str("\\f"),
            '\'' | '<' | '>' | '&' => o.push_str(&format!("\\u{:04X}", c as u32)),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04X}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

/// Registers `$create(Type, props, null, refs[, $get(element)])` the way `ScriptManager.RegisterScriptDescriptors` writes it.
pub fn create(cx: &mut Ctx, ty: &str, d: &Desc, element: Option<&str>) {
    let props = if d.props.is_empty() {
        "null".to_owned()
    } else {
        format!("{{{}}}", d.props.iter().map(|(k, v)| format!("{}:{v}", js_json(k))).collect::<Vec<_>>().join(","))
    };
    let events = if d.events.is_empty() {
        "null".to_owned()
    } else {
        format!("{{{}}}", d.events.iter().map(|(k, v)| format!("{}:{v}", js_json(k))).collect::<Vec<_>>().join(", "))
    };
    let refs = if d.refs.is_empty() {
        "null".to_owned()
    } else {
        format!("{{{}}}", d.refs.iter().map(|(k, v)| format!("{}:{v}", js_json(k))).collect::<Vec<_>>().join(","))
    };
    let el = element.map_or(String::new(), |e| format!(", $get(\"{e}\")"));
    cx.startup.push(format!("Sys.Application.add_init(function() {{\r\n    $create({ty}, {props}, {events}, {refs}{el});\r\n}});\r\n"));
}

/// `Identity.Name.GetHashCode()` of the 64-bit .NET Framework (`string.GetHashCode`, not randomized).
pub fn dotnet_hash(s: &str) -> i32 {
    let (mut h1, mut h2) = (5381u32, 5381u32);
    let u: Vec<u16> = s.encode_utf16().collect();
    let mut i = 0;
    while i < u.len() {
        h1 = (h1.wrapping_shl(5).wrapping_add(h1)) ^ u32::from(u[i]);
        if i + 1 >= u.len() {
            break;
        }
        h2 = (h2.wrapping_shl(5).wrapping_add(h2)) ^ u32::from(u[i + 1]);
        i += 2;
    }
    h1.wrapping_add(h2.wrapping_mul(1_566_083_941)) as i32
}

pub fn render(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    match c.k {
        K::EcpProfile => profile(cx, c),
        K::ModalDialog => modal_dialog(cx, c),
        K::ModalPopup => modal_popup(cx, c),
        K::EcpApplication => application(cx, c),
        K::DropDownButton => drop_down(cx, c, false),
        K::NavHelp => drop_down(cx, c, true),
        K::Navigation => navigation(cx, c),
        K::CmdLog => {
            let mut d = Desc::default();
            d.str("id", &c.cid);
            create(cx, "CmdLogCtrl", &d, None);
            Ok(())
        }
        K::PerfMonitor => {
            let on = |k: &str| cx.app.get(k).is_some_and(|v| v.eq_ignore_ascii_case("true"));
            if on("showperformanceconsole") || on("logperformancedata") {
                return unsupported("PerfMonitor with ShowPerformanceConsole");
            }
            Ok(())
        }
        _ => unsupported("not an ECP control"),
    }
}

fn app_bool(cx: &Ctx, key: &str) -> bool {
    cx.app.get(key).is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

fn profile(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut d = Desc::default();
    d.str_nonempty("DisplayName", &cx.page.display_name.clone());
    d.str_nonempty("Language", cx.env.culture);
    d.str_nonempty("UserIDHash", &dotnet_hash(cx.env.user_name).to_string());
    d.str_nonempty("Theme", &cx.theme(""));
    d.str_nonempty("ScriptPath", &format!("/ecp/{}/scripts/", cx.env.build));
    d.str("DecodedDirectionMark", if cx.env.is_rtl() { "\u{200F}" } else { "\u{200E}" });
    d.bool("IsDataCenter", false);
    d.bool("IsCrossPremiseMigration", false);
    d.bool("AllowMailboxArchiveOnlyMigration", true);
    d.bool("AllowRemoteOnboardingMovesOnly", false);
    // ClientInstrumentationProbability (default 1.0): the page is instrumented when a random draw is below it
    let prob: f64 = cx.app.get("clientinstrumentationprobability").and_then(|v| v.parse().ok()).filter(|p| (0.0..=1.0).contains(p)).unwrap_or(1.0);
    let r = (cx.env.random)(4);
    let draw = f64::from(u32::from_le_bytes([r[0], r[1], r[2], r[3]]) % 100_000) / 100_000.0;
    d.bool("IsInstrumentationEnabled", draw < prob);
    let dur: i64 = cx.app.get("clientinstrumentationuploadduration").and_then(|v| v.parse().ok()).filter(|v| *v >= 1).unwrap_or(55);
    d.raw("InstrumentationUploadDuration", dur.to_string());
    d.bool("IsResilienceEnabled", app_bool(cx, "resilienceenabled"));
    if app_bool(cx, "enablewizardnextonerror") {
        d.bool("EnableWizardNextOnError", true);
    }
    d.str("HighContrastCssFile", &cx.theme(if cx.env.is_rtl() { "HighContrast-rtl.css" } else { "HighContrast.css" }));
    d.str("FlurryApplicationId", "");
    d.bool("IsEaiEnabled", true);
    d.str("id", &c.cid);
    create(cx, "EcpProfile", &d, None);
    Ok(())
}

fn modal_dialog(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    if cx.modal_seen {
        return unsupported("only one ModalDialog is allowed in one page");
    }
    cx.modal_seen = true;
    let id = &c.cid;
    cx.w.add_attr("id", id);
    cx.w.add_attr("class", "ModalDlg");
    cx.w.add_attr("style", "display:none");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("id", &format!("{id}_frm"));
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    cx.w.add_attr("id", &format!("{id}_hiddenPanel"));
    cx.w.add_attr("style", "display:none;");
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    // ModalPopupExtender (BehaviorID modalpopupextenderDialog, target hiddenPanel)
    let mut d = Desc::default();
    d.str("BackgroundCssClass", "ModalDlgBackground");
    d.str("PopupControlID", id);
    d.str("id", "modalpopupextenderDialog");
    create(cx, "AjaxControlToolkit.ModalPopupBehavior", &d, Some(&format!("{id}_hiddenPanel")));
    cx.w.render_end_tag();
    // MessageBoxButton.OK = 4
    let mut m = Desc::default();
    m.raw("Buttons", "4");
    create(cx, "MessageBox", &m, Some(id));
    Ok(())
}

fn modal_popup(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let prefix = c.cid.strip_suffix(c.id.as_deref().unwrap_or("")).unwrap_or("");
    let mut d = Desc::default();
    d.str_nonempty("BackgroundCssClass", c.attr("BackgroundCssClass").unwrap_or(""));
    if let Some(p) = c.attr("PopupControlID") {
        d.str("PopupControlID", &format!("{prefix}{p}"));
    }
    d.str("id", c.attr("BehaviorID").unwrap_or(&c.cid));
    let target = c.attr("TargetControlID").map(|t| format!("{prefix}{t}"));
    create(cx, "AjaxControlToolkit.ModalPopupBehavior", &d, target.as_deref());
    Ok(())
}

fn application(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut d = Desc::default();
    d.str("id", &c.cid);
    if let Some(n) = c.attr("NavigationID") {
        d.component("Navigation", n);
    }
    let int = |name: &str| c.attr(name).and_then(|v| v.parse::<i64>().ok());
    if let Some(v) = int("MaxQueuedPerfRecords").filter(|v| *v != 50) {
        d.raw("MaxQueuedPerfRecords", v.to_string());
    }
    if let Some(v) = int("NotificationRefreshInterval").filter(|v| *v != 30000) {
        d.raw("NotificationRefreshInterval", v.to_string());
    }
    if let Some(v) = int("HeartbeatRefreshInterval") {
        d.raw("HeartbeatRefreshInterval", v.to_string());
    }
    create(cx, "EcpApplication", &d, None);
    Ok(())
}

// ---- commands, tool bars, menus ------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sprite {
    None,
    HelpCommand,
}

impl Sprite {
    /// `CommandSprite.GetCssClass`: the base class and the style of the sprite id (table `ImageStyles`).
    fn css(self) -> &'static str {
        match self {
            Sprite::None => "",
            Sprite::HelpCommand => "CommandSprite AV-CS",
        }
    }
}

/// `WebControls/Command`, `SeparatorCommand`, `DropDownCommand`.
#[derive(Clone, Debug)]
pub struct Cmd {
    pub name: String,
    pub text: String,
    /// `OnClientClick`; `None` is the default `<TypeName>Handler`.
    pub on_click: Option<String>,
    pub sprite: Sprite,
    pub alt: String,
    pub visible: bool,
    pub separator: bool,
    pub handler: Option<String>,
    pub drop: Option<DropCmds>,
}

#[derive(Clone, Debug)]
pub struct DropCmds {
    pub default_name: String,
    pub cmds: Vec<Cmd>,
}

impl Cmd {
    pub fn new(name: &str, text: &str) -> Cmd {
        Cmd { name: name.into(), text: text.into(), on_click: None, sprite: Sprite::None, alt: String::new(), visible: true, separator: false, handler: None, drop: None }
    }

    pub fn separator() -> Cmd {
        Cmd { separator: true, ..Cmd::new("", "") }
    }

    fn onclick_js(&self) -> String {
        let h = match (&self.on_click, &self.drop) {
            (Some(o), _) => o.clone(),
            (None, Some(_)) => "DropDownCommandHandler".to_owned(),
            (None, None) => "CommandHandler".to_owned(),
        };
        if h.is_empty() { "null".to_owned() } else { format!("function($_){{ return {h}($_)}}") }
    }

}

/// `ContextMenuItem.ToJavaScript`.
fn menu_item_js(c: &Cmd) -> String {
    if c.separator {
        return "new MenuSeparator()".to_owned();
    }
    // name, DefaultCommand, ShortCut, SelectionMode, onclick, RefreshAction, condition, GroupId, HideOnDisable, Visible, ConfirmDialogType, 3 messages, UseCustom
    let mut s = format!(
        "new ContextMenuItem(\"{}\",false,\"\",\"SelectionIndependent\",{},\"SingleRow\",null,\"\",false,{},\"Warning\",\"\",\"\",\"\",false",
        c.name,
        c.onclick_js(),
        if c.visible { "true" } else { "false" }
    );
    s.push_str(",\"\",false,false,false,false,false,false,false,\"\",\"\",-1,-1,\"\",\"\"");
    s.push_str(",\"\",false,\"\",\"\",\"\"");
    s.push_str(&format!(",true,\"{}\",\"{}\",\"{}\",\"\"", js_encode(&c.text), c.sprite.css(), js_encode(&c.alt)));
    match &c.handler {
        Some(h) => s.push_str(&format!(", new {h}()")),
        None => s.push_str(",\"\""),
    }
    s.push(')');
    s
}

/// Renders one `DropDownButton` (or `NavigationHelpControl`): the span, the tool bar with its split button and the menu.
fn drop_down(cx: &mut Ctx, c: &Ctl, help: bool) -> Res<()> {
    let cmd = if help { cx.page.help_command.clone() } else { cx.page.name_command.clone() };
    let Some(cmd) = cmd else { return Ok(()) };
    let Some(drop) = cmd.drop.clone() else { return unsupported("drop down without commands") };
    let more = cx.env.string("Strings", "More")?;
    let tb = format!("{}_toolbar", c.cid);
    let item_id = format!("{tb}_{}", cmd.name);
    let menu_id = format!("{item_id}_DropDown");
    let clear = cx.theme("clear1x1.gif");
    let visible: Vec<&Cmd> = drop.cmds.iter().filter(|x| x.visible).collect();
    if visible.is_empty() {
        return unsupported("drop down without visible commands");
    }
    let default_cmd = drop.cmds.iter().find(|x| !drop.default_name.is_empty() && x.name == drop.default_name);
    let button_enabled = default_cmd.is_some() || visible.iter().any(|_| true);

    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    cx.w.render_begin_tag("span");
    // ToolBar
    cx.w.add_attr("id", &tb);
    cx.w.add_attr("class", " floatLeft ToolBar");
    cx.w.add_attr("role", "toolbar");
    cx.w.render_begin_tag("div");
    // ToolBarSplitButton
    cx.w.add_attr("id", &item_id);
    cx.w.add_attr("class", "ToolBarItem  SplitButton");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("role", "presentation");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", if button_enabled { "EnabledButtonPart" } else { "DisabledButtonPart" });
    cx.w.render_begin_tag("td");
    // ToolBarButton
    cx.w.add_attr("class", "SplitButtonButtonPart");
    cx.w.render_begin_tag("div");
    let has_image = cmd.sprite != Sprite::None;
    if !cmd.text.is_empty() || has_image {
        if cmd.text.is_empty() {
            cx.w.add_attr("title", &cmd.alt);
        }
        cx.w.add_attr("class", "ToolBarButtonLnk");
        cx.w.add_attr("onclick", "javascript:return false;");
        cx.w.add_attr("role", "button");
        cx.w.add_attr_raw("href", "#");
        cx.w.render_begin_tag("a");
        if has_image {
            cx.w.add_attr("class", &format!("ToolBarImage {}", cmd.sprite.css()));
            cx.w.add_attr("title", &cmd.alt);
            cx.w.add_attr_raw("src", &clear);
            cx.w.add_attr("alt", &cmd.alt);
            cx.w.render_begin_tag("img");
            cx.w.render_end_tag();
        }
        let (txt, cls) = if cmd.text.is_empty() { (cmd.alt.clone(), "ToolBarButtonImageAlter") } else { (cmd.text.clone(), "ToolBarButtonSpan") };
        cx.w.add_attr("class", cls);
        cx.w.render_begin_tag("span");
        cx.w.write(&encode_text(&txt));
        cx.w.render_end_tag();
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // arrow
    cx.w.add_attr("class", "SplitButtonArrow EnabledSplitArrow");
    cx.w.add_attr("align", "center");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("title", &more);
    cx.w.add_attr("class", "ToolBarButtonLnk");
    cx.w.add_attr("role", "button");
    cx.w.add_attr("aria-haspopup", "true");
    cx.w.add_attr("onclick", "javascript:return false;");
    cx.w.add_attr_raw("href", "#");
    cx.w.render_begin_tag("a");
    cx.w.add_attr("class", " SplitButtonImage CommandSprite EnabledArrow");
    cx.w.add_attr("title", &more);
    cx.w.add_attr_raw("src", &clear);
    cx.w.add_attr("alt", &more);
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    cx.w.add_attr("class", "SplitButtonImageAlter");
    cx.w.render_begin_tag("span");
    cx.w.write("&#9660;");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // ContextMenu
    cx.w.add_attr("id", &menu_id);
    cx.w.add_attr("class", "hidden");
    cx.w.add_attr("role", "menu");
    cx.w.render_begin_tag("div");
    for m in &visible {
        if m.separator {
            cx.w.add_attr("class", "MenuSeparator");
            cx.w.render_begin_tag("div");
            cx.w.render_end_tag();
            continue;
        }
        if m.sprite != Sprite::None {
            return unsupported("menu item with an image");
        }
        cx.w.add_attr("class", "MenuItem MenuItemNoImage");
        cx.w.add_attr("role", "menuitem");
        cx.w.render_begin_tag("div");
        cx.w.add_attr("onclick", "javascript:return false;");
        cx.w.add_attr_raw("href", "#");
        cx.w.render_begin_tag("a");
        if !m.text.is_empty() {
            cx.w.add_attr("class", "MenuItemContent");
            cx.w.render_begin_tag("span");
            cx.w.write(&encode_text(&m.text));
            cx.w.render_end_tag();
        }
        cx.w.render_end_tag();
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag(); // split button
    cx.w.render_end_tag(); // toolbar

    // ToolBarSplitButton.ToJavaScript
    let menu_js = format!("new ContextMenu($get('{menu_id}'),[{}])", visible.iter().map(|m| menu_item_js(m)).collect::<Vec<_>>().join(","));
    let split = format!(
        "new ToolBarSplitButton(\"{}\",{menu_js},\"{}\",false,\"SelectionIndependent\",{},\"SingleRow\",null,\"\",false,{},\"Warning\",\"\",\"\",\"\")",
        drop.default_name,
        cmd.name,
        cmd.onclick_js(),
        if cmd.visible { "true" } else { "false" }
    );
    let mut d = Desc::default();
    d.raw("AdditionalItems", "[]");
    d.raw("Items", format!("[{split}]"));
    create(cx, "ToolBar", &d, Some(&tb));
    let mut d2 = Desc::default();
    d2.component("ToolBar", &tb);
    create(cx, "DropDownButton", &d2, Some(&c.cid));
    cx.w.render_end_tag(); // span
    Ok(())
}

fn navigation(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let Some(tree) = cx.page.nav.clone() else { return unsupported("navigation without a tree") };
    let mut d = Desc::default();
    d.raw("NavTree", tree.to_json());
    d.str("ServerVersion", cx.env.build);
    if cx.page.has_hybrid {
        d.bool("DisableHybridSyncCheck", false);
        d.raw("HybridSyncTimeoutInSeconds", "90");
    }
    d.bool("CmdletLoggingEnabled", true);
    if app_bool(cx, "showperformanceconsole") {
        d.bool("ShowPerfConsole", true);
    }
    let rbac = cx.page.rbac_data.iter().map(|(k, v)| format!("{}:{v}", js_json(k))).collect::<Vec<_>>().join(",");
    d.raw("RbacData", format!("{{\"__type\":\"JsonDictionaryOfboolean:#Microsoft.Exchange.Management.ControlPanel\",{rbac}}}"));
    d.bool("IsLegacyLogOff", true);
    d.str("id", &c.cid);
    create(cx, "Navigation", &d, None);
    Ok(())
}

/// `UpdateProgressPopUp` at the end of the form: the table with the progress image and the hidden panel, the modal popup behaviour
/// and the `UpdateProgressPopUp` descriptor.
pub fn progress_popup(cx: &mut Ctx) -> Res<()> {
    let id = "ctl02";
    let text = cx.env.string("Strings", "Processing")?;
    cx.w.add_attr("id", id);
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("class", "progress");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &format!("{id}_imgProgressIndicator"));
    cx.w.add_attr("title", &text);
    cx.w.add_attr("class", "progressImg");
    cx.w.add_attr_raw("src", &cx.theme("progress.gif"));
    cx.w.add_attr("alt", &text);
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_begin_tag("td");
    cx.w.add_attr("id", &format!("{id}_lblProgressDescription"));
    cx.w.add_attr("class", "progressInfo");
    cx.w.render_begin_tag("span");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.add_attr("id", &format!("{id}_hiddenPanel"));
    cx.w.add_attr("style", "display:none;");
    cx.w.render_begin_tag("div");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.write_line();
    let behavior = format!("{id}_updateprogressmodalpopupextender_behavior");
    let mut d = Desc::default();
    d.str("BackgroundCssClass", "ModalDlgBackground");
    d.str("PopupControlID", id);
    d.str("id", &behavior);
    create(cx, "AjaxControlToolkit.ModalPopupBehavior", &d, Some(&format!("{id}_hiddenPanel")));
    let mut d = Desc::default();
    d.raw("DisplayAfter", "0");
    d.str("PopupBehaviorID", &behavior);
    d.raw("ProcessingTextLabel", format!("$get({})", js_json(&format!("{id}_lblProgressDescription"))));
    create(cx, "UpdateProgressPopUp", &d, Some(id));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dotnet_string_hash_matches_the_lab() {
        // lab: UserIDHash of `svc-rea`
        assert_eq!(dotnet_hash("svc-rea"), 1_275_641_453);
    }

    #[test]
    fn javascript_escaping() {
        assert_eq!(js_json("a'b<c>\"\\"), "\"a\\u0027b\\u003cc\\u003e\\\"\\\\\"");
        assert_eq!(js_encode("x?v=1&l=0"), "x?v=1\\u0026l=0");
        assert_eq!(js_json("\u{200E}"), "\"\u{200E}\"");
    }
}
