//! The commands of a tool bar (`WebControls/Command` and its subclasses), the tool bar itself and the context menus:
//! the markup `ToolBar.RenderChildren`/`ToolBarButton`/`ToolBarSplitButton`/`ContextMenuItem` write and the `new ToolBarButton(...)`
//! constructors of their `ToJavaScript`.

use super::ecp::{Desc, create, js_encode};
use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::render::Ctx;
use super::sprites;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Popup,
    Wizard,
    Properties,
    Task,
    DropDown,
    InlineSearch,
    Refresh,
    LocalSearch,
}

/// One command after the roles filter.
#[derive(Clone, Debug)]
pub struct Command {
    pub kind: Kind,
    pub name: String,
    pub text: String,
    pub default_command: bool,
    pub shortcut: String,
    /// `SelectionIndependent`, `RequiresSingleSelection`, `SupportsMultipleSelection`...
    pub selection: String,
    /// `None`: `<TypeName>Handler`.
    pub on_click: String,
    pub refresh: String,
    pub condition: String,
    pub group: String,
    pub hide_on_disable: bool,
    pub visible: bool,
    pub confirm_type: String,
    pub single_msg: String,
    pub detail_msg: String,
    pub multi_msg: String,
    pub custom_confirm: bool,
    /// `CommandSprite.GetCssClass(ImageId)`.
    pub sprite: String,
    pub custom_sprite: String,
    pub image_alt: String,
    pub description: String,
    pub as_more: bool,
    pub client_handler: String,
    pub separator: bool,
    // navigate / popup
    pub url: String,
    /// `NavigateUrl` after `NavigateCommand.PreRender` (`Control.ResolveClientUrl`).
    pub url_resolved: String,
    pub target: String,
    pub selection_param: String,
    pub dialog: (i32, i32),
    pub single_instance: bool,
    pub resizable: bool,
    pub use_default_window: bool,
    // task
    pub action: String,
    pub long_running: bool,
    pub in_progress: String,
    pub stopped: String,
    pub completed: String,
    // drop down
    pub subs: Vec<Command>,
    pub default_name: String,
    pub hide_arrow: bool,
    // inline search
    pub move_id: String,
    pub moved_css: String,
}

/// `Size` of `DialogSize="510,564"` (width, height).
fn size_of(v: &str) -> Option<(i32, i32)> {
    let (w, h) = v.split_once(',')?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

fn type_name(tag: &str) -> &'static str {
    match tag {
        "ecp:wizardcommand" => "WizardCommand",
        "ecp:propertiescommand" => "PropertiesCommand",
        "ecp:viewdetailscommand" => "ViewDetailsCommand",
        "ecp:removecommand" => "RemoveCommand",
        "ecp:taskcommand" => "TaskCommand",
        "ecp:popupcommand" => "PopupCommand",
        "ecp:dropdowncommand" => "DropDownCommand",
        "ecp:localsearchfiltercommand" => "LocalSearchFilterCommand",
        "ecp:viewo365reportcommand" => "ViewO365ReportCommand",
        _ => "Command",
    }
}

pub const COMMAND_TAGS: [&str; 10] = ["ecp:command", "ecp:wizardcommand", "ecp:propertiescommand", "ecp:viewdetailscommand", "ecp:removecommand", "ecp:taskcommand", "ecp:popupcommand", "ecp:dropdowncommand", "ecp:localsearchfiltercommand", "ecp:viewo365reportcommand"];

impl Command {
    fn base(kind: Kind, name: &str) -> Command {
        Command {
            kind,
            name: name.to_owned(),
            text: String::new(),
            default_command: false,
            shortcut: String::new(),
            selection: "SelectionIndependent".into(),
            on_click: String::new(),
            refresh: "SingleRow".into(),
            condition: String::new(),
            group: String::new(),
            hide_on_disable: false,
            visible: true,
            confirm_type: "Warning".into(),
            single_msg: String::new(),
            detail_msg: String::new(),
            multi_msg: String::new(),
            custom_confirm: false,
            sprite: String::new(),
            custom_sprite: String::new(),
            image_alt: String::new(),
            description: String::new(),
            as_more: false,
            client_handler: String::new(),
            separator: false,
            url: String::new(),
            url_resolved: String::new(),
            target: "_blank".into(),
            selection_param: "id".into(),
            dialog: (710, 564),
            single_instance: false,
            resizable: false,
            use_default_window: false,
            action: String::new(),
            long_running: false,
            in_progress: String::new(),
            stopped: String::new(),
            completed: String::new(),
            subs: Vec::new(),
            default_name: String::new(),
            hide_arrow: false,
            move_id: String::new(),
            moved_css: String::new(),
        }
    }

    /// A plain `Command(text, sprite)` of a control (`EcpCollectionEditor.InitListviewCommandCollection`): `on_click` is the script
    /// the handler calls, `sprite` the `CommandSprite.SpriteId` name.
    pub fn plain(name: &str, selection: &str, on_click: &str, image_alt: &str, sprite: &str) -> Command {
        let mut c = Command::base(Kind::Plain, name);
        c.selection = selection.to_owned();
        c.on_click = on_click.to_owned();
        c.image_alt = image_alt.to_owned();
        c.sprite = sprites::css_class(sprite).unwrap_or_default();
        c
    }

    /// `RemoveCommand`: `Command.CoerceRefreshAction` turns the `Delete` shortcut's refresh into `RemoveSingleRow`; the client handler is
    /// the one of the command type (`Command.ClientHandler`: `<Type>Handler`).
    pub fn into_remove(mut self) -> Command {
        self.shortcut = "Delete".to_owned();
        self.refresh = "RemoveSingleRow".to_owned();
        self.on_click = "RemoveCommandHandler".to_owned();
        self
    }

    pub fn into_default(mut self) -> Command {
        self.default_command = true;
        self
    }

    /// `Refresh` command `ListView.OnLoad` adds.
    pub fn refresh(cx: &Ctx) -> Res<Command> {
        let mut c = Command::base(Kind::Refresh, "Refresh");
        c.on_click = "RefreshCommandHandler".into();
        c.image_alt = cx.env.string("Strings", "RefreshCommandText")?;
        c.sprite = sprites::css_class("ListViewRefresh").unwrap_or_default();
        Ok(c)
    }

    /// `InlineSearchBarCommand` of `ListView.CreateChildControls`.
    pub fn inline_search(cx: &Ctx, search_id: &str) -> Res<Command> {
        let mut c = Command::base(Kind::InlineSearch, "MoveToToolbar");
        c.on_click = "InlineSearchBarCommandHandler".into();
        c.image_alt = cx.env.string("Strings", "SearchCommandText")?;
        c.sprite = sprites::css_class("SearchDefault").unwrap_or_default();
        c.move_id = search_id.to_owned();
        c.moved_css = "ToolBarSearchBar".into();
        Ok(c)
    }

    /// Reads a command element. The constructor defaults of each class come first, then the attributes.
    pub fn parse(cx: &Ctx, c: &Ctl, tag: &str) -> Res<Command> {
        let ty = type_name(tag);
        let kind = match tag {
            "ecp:wizardcommand" => Kind::Wizard,
            "ecp:propertiescommand" | "ecp:viewdetailscommand" => Kind::Properties,
            "ecp:taskcommand" => Kind::Task,
            "ecp:popupcommand" => Kind::Popup,
            "ecp:dropdowncommand" => Kind::DropDown,
            "ecp:localsearchfiltercommand" => Kind::LocalSearch,
            _ => Kind::Plain,
        };
        let mut m = Command::base(kind.clone(), "");
        m.on_click = format!("{ty}Handler");
        if tag == "ecp:viewo365reportcommand" {
            if c.attr("Roles").is_none_or(|r| cx.env.roles.is_in_any_role(r)) {
                return unsupported("ViewO365ReportCommand is not ported");
            }
            m.name = c.attr("Name").unwrap_or("").to_owned();
            return Ok(m);
        }
        match kind {
            Kind::Wizard => m.name = "New".into(),
            Kind::Properties => {
                m.name = "Edit".into();
                m.selection = "RequiresSingleSelection".into();
                m.default_command = true;
                m.single_instance = true;
                m.image_alt = cx.env.string("Strings", "PropertiesCommandText")?;
                m.sprite = sprites::css_class("ToolBarProperties").unwrap_or_default();
            }
            Kind::Task => m.selection = "SupportsMultipleSelection".into(),
            Kind::Plain if tag == "ecp:removecommand" => {
                m.name = "Delete".into();
                m.shortcut = "Delete".into();
                m.refresh = "RemoveSingleRow".into();
                m.selection = "SupportsMultipleSelection".into();
                m.image_alt = cx.env.string("Strings", "DeleteCommandText")?;
                m.sprite = sprites::css_class("ToolBarDelete").unwrap_or_default();
            }
            Kind::LocalSearch => m.dialog = (670, 450),
            _ => {}
        }
        if tag == "ecp:viewdetailscommand" {
            m.dialog = (515, 475);
            m.on_click = "ViewDetailsCommandHandler".into();
            m.image_alt = cx.env.string("Strings", "ViewDetailsCommandText")?;
        }
        if tag == "ecp:removecommand" {
            m.name = "Delete".into();
            m.shortcut = "Delete".into();
            m.refresh = "RemoveSingleRow".into();
            m.selection = "SupportsMultipleSelection".into();
            m.image_alt = cx.env.string("Strings", "DeleteCommandText")?;
            m.sprite = sprites::css_class("ToolBarDelete").unwrap_or_default();
        }
        for (k, v) in &c.attrs {
            if k.contains('\u{0}') {
                continue;
            }
            let t = v.eq_ignore_ascii_case("true");
            match k.to_ascii_lowercase().as_str() {
                "name" => m.name = v.clone(),
                "text" => m.text = v.clone(),
                "condition" => m.condition = v.clone(),
                "groupid" => m.group = v.clone(),
                "singleselectionconfirmmessage" => m.single_msg = v.clone(),
                "multiselectionconfirmmessage" => m.multi_msg = v.clone(),
                "selectionconfirmmessagedetail" => m.detail_msg = v.clone(),
                "defaultcommand" => m.default_command = t,
                "shortcut" => {
                    m.shortcut = v.clone();
                    if v == "Delete" && m.refresh == "SingleRow" {
                        m.refresh = "RemoveSingleRow".into();
                    }
                }
                "refreshaction" => {
                    m.refresh = v.clone();
                    if m.shortcut == "Delete" && m.refresh == "SingleRow" {
                        m.refresh = "RemoveSingleRow".into();
                    }
                }
                "hideondisable" => m.hide_on_disable = t,
                "visible" => m.visible = t,
                "imageid" => match sprites::css_class(v) {
                    Some(s) => m.sprite = s,
                    None => return unsupported(format!("command {}: unknown ImageId {v}", m.name)),
                },
                "customspritecss" => m.custom_sprite = v.clone(),
                "onclientclick" => m.on_click = v.clone(),
                "selectionmode" => m.selection = v.clone(),
                "usecustomconfirmdialog" => m.custom_confirm = t,
                "confirmdialogtype" => m.confirm_type = v.clone(),
                "asmoreoption" => m.as_more = t,
                "clientcommandhandler" => m.client_handler = v.clone(),
                "imagealttext" => m.image_alt = v.clone(),
                "description" => m.description = v.clone(),
                "navigateurl" => m.url = v.clone(),
                "targetframe" => m.target = v.clone(),
                "selectionparametername" => m.selection_param = v.clone(),
                "dialogsize" => m.dialog = size_of(v).ok_or_else(|| super::engine::Unsupported(format!("DialogSize {v}")))?,
                "singleinstance" => m.single_instance = t,
                "resizable" => m.resizable = t,
                "usedefaultwindow" => m.use_default_window = t,
                "actionname" => m.action = v.clone(),
                "islongrunning" => m.long_running = t,
                "inprogressdescription" => m.in_progress = v.clone(),
                "stoppeddescription" => m.stopped = v.clone(),
                "completeddescription" => m.completed = v.clone(),
                "defaultcommandname" => m.default_name = v.clone(),
                "hidearrow" => m.hide_arrow = t,
                "hasbookmark" => {
                    if !t && !c.attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("DialogSize")) {
                        m.dialog = (510, 564);
                    }
                }
                "roles" | "bypassurlcheck" | "id" | "runat" | "skinid" => {}
                // `Command.AllowAddSubCommandIcon` only guards a debug check
                "allowaddsubcommandicon" => {}
                other => return unsupported(format!("command {}: unsupported attribute {other}", m.name)),
            }
        }
        m.url_resolved = if m.url.is_empty() { String::new() } else { super::inputs::resolve_client_url(cx, &m.url) };
        if m.kind == Kind::DropDown {
            // `DropDownCommand` with child commands (`<Commands>`: a plain tag, so its commands are children of this control)
            for sub in &c.kids {
                if let K::Ext(st) = &sub.k {
                    if COMMAND_TAGS.contains(&st.as_str()) {
                        m.subs.push(Command::parse(cx, sub, st)?);
                    } else if st == "ecp:separatorcommand" {
                        m.subs.push(Command { separator: true, ..Command::base(Kind::Plain, "") });
                    }
                }
            }
        }
        Ok(m)
    }

    /// `Command.IsAccessibleToUser` and the overrides of `NavigateCommand` and `DropDownCommand`.
    pub fn accessible(cx: &Ctx, c: &Ctl, m: &Command) -> bool {
        if m.kind == Kind::DropDown {
            return m.subs.iter().zip(sub_ctls(c)).any(|(s, sc)| !s.separator && sc.is_none_or(|sc| Command::accessible(cx, sc, s)));
        }
        let url_ok = match m.kind {
            Kind::Popup | Kind::Wizard | Kind::Properties | Kind::LocalSearch => {
                // `NavigateCommand`: `BypassUrlCheck || LoginUtil.CheckUrlAccess(NavigateUrl)`
                c.attr("BypassUrlCheck").is_some_and(|v| v.eq_ignore_ascii_case("true")) || cx.url_access(&m.url)
            }
            _ => true,
        };
        url_ok && c.attr("Roles").is_none_or(|r| cx.env.roles.is_in_any_role(r))
    }
}

/// The command elements among the children of a drop down, in the order `Command::parse` read them.
fn sub_ctls(c: &Ctl) -> Vec<Option<&Ctl>> {
    c.kids.iter().filter(|k| matches!(&k.k, K::Ext(t) if COMMAND_TAGS.contains(&t.as_str()) || t == "ecp:separatorcommand")).map(Some).collect()
}

/// The commands of a `<Commands>` element after the roles filter (`ToolBar.ApplyRolesFilter`, `DropDownCommand.ApplyRolesFilter`).
pub fn parse_commands(cx: &Ctx, holder: &Ctl) -> Res<Vec<Command>> {
    let mut out = Vec::new();
    for k in &holder.kids {
        let K::Ext(t) = &k.k else { continue };
        if t == "ecp:separatorcommand" {
            out.push(Command { separator: true, ..Command::base(Kind::Plain, "") });
            continue;
        }
        if !COMMAND_TAGS.contains(&t.as_str()) {
            // columns, type mappings and other property elements of the owner
            continue;
        }
        let mut m = Command::parse(cx, k, t)?;
        if m.kind == Kind::DropDown {
            // filter the children first
            let ctls = sub_ctls(k);
            let mut kept = Vec::new();
            for (s, sc) in m.subs.iter().zip(ctls) {
                if s.separator || sc.is_none_or(|sc| Command::accessible(cx, sc, s)) {
                    kept.push(s.clone());
                }
            }
            // separators at the ends or doubled are removed
            let mut i = kept.len();
            while i > 0 {
                i -= 1;
                if kept[i].separator && (i == kept.len() - 1 || i == 0 || kept[i - 1].separator) {
                    kept.remove(i);
                }
            }
            m.subs = kept;
        }
        if Command::accessible(cx, k, &m) {
            out.push(m);
        }
    }
    Ok(out)
}

fn bool_js(b: bool) -> &'static str {
    if b { "true" } else { "false" }
}

impl Command {
    fn handler_js(&self) -> String {
        if self.on_click.is_empty() { "null".to_owned() } else { format!("function($_){{ return {}($_)}}", self.on_click) }
    }

    fn condition_js(&self) -> String {
        if self.condition.is_empty() { "null".to_owned() } else { format!("function($_){{ return {}}}", self.condition) }
    }

    fn selection_independent(&self) -> bool {
        self.selection == "SelectionIndependent"
    }

    /// The 15 fields `ToolBarButton.ToJavaScript` and `ContextMenuItem.ToJavaScript` share, then the popup, task and text parts.
    fn common_js(&self, ty: &str, button: bool, url_resolved: &str) -> String {
        let mut s = format!(
            "new {ty}(\"{}\",{},\"{}\",\"{}\",{},\"{}\",{},\"{}\",{},{},\"{}\",\"{}\",\"{}\",\"{}\",{}",
            self.name,
            bool_js(self.default_command),
            self.shortcut,
            self.selection,
            self.handler_js(),
            self.refresh,
            self.condition_js(),
            self.group,
            bool_js(self.hide_on_disable),
            bool_js(self.visible),
            self.confirm_type,
            js_encode(&self.single_msg),
            js_encode(&self.detail_msg),
            js_encode(&self.multi_msg),
            bool_js(self.custom_confirm)
        );
        if matches!(self.kind, Kind::Popup | Kind::Wizard | Kind::Properties | Kind::LocalSearch) {
            s.push_str(&format!(
                ",\"{}\",{},false,false,false,false,{},{},\"{}\",\"{}\",-1,-1,\"{}\",\"{}\"",
                self.selection_param,
                bool_js(self.use_default_window),
                bool_js(self.resizable),
                bool_js(self.single_instance),
                js_encode(url_resolved),
                self.target,
                self.dialog.1,
                self.dialog.0
            ));
        } else {
            s.push_str(",\"\",false,false,false,false,false,false,false,\"\",\"\",-1,-1,\"\",\"\"");
        }
        if self.kind == Kind::Task {
            s.push_str(&format!(
                ",\"{}\",{},\"{}\",\"{}\",\"{}\"",
                self.action,
                bool_js(self.long_running),
                js_encode(&self.in_progress),
                js_encode(&self.stopped),
                js_encode(&self.completed)
            ));
        } else {
            s.push_str(",\"\",false,\"\",\"\",\"\"");
        }
        let sprite = if button && !self.custom_sprite.is_empty() { self.custom_sprite.clone() } else { self.sprite.clone() };
        s.push_str(&format!(",true,\"{}\",\"{}\",\"{}\",\"{}\"", js_encode(&self.text), sprite, js_encode(&self.image_alt), js_encode(&self.description)));
        if self.client_handler.is_empty() {
            s.push_str(",\"\"");
        } else {
            s.push_str(&format!(", new {}()", self.client_handler));
        }
        s.push(')');
        s
    }

    pub fn menu_item_js(&self) -> String {
        if self.separator {
            return "new MenuSeparator()".to_owned();
        }
        self.common_js("ContextMenuItem", false, &self.url_resolved)
    }

    fn button_js(&self) -> String {
        self.common_js("ToolBarButton", true, &self.url_resolved)
    }

    fn move_button_js(&self) -> String {
        format!(
            "new ToolBarMoveButton(\"{}\",{},\"{}\",\"{}\",{},\"{}\",{},\"{}\",{},{},true,\"{}\",\"{}\",\"{}\",\"{}\",\"{}\",\"{}\")",
            self.name,
            bool_js(self.default_command),
            self.shortcut,
            self.selection,
            self.handler_js(),
            self.refresh,
            self.condition_js(),
            self.group,
            bool_js(self.hide_on_disable),
            bool_js(self.visible),
            js_encode(&self.text),
            self.sprite,
            js_encode(&self.image_alt),
            js_encode(&self.description),
            self.move_id,
            self.moved_css
        )
    }
}

/// A `ToolBar` with its commands. Renders the tool bar div and registers the `ToolBar` descriptor; `id` is the client id, `css` the
/// control's own class (`ListViewToolBar`).
pub fn render_toolbar(cx: &mut Ctx, id: &str, css: &str, commands: &[Command]) -> Res<()> {
    // ToolBar.RenderChildren: commands with AsMoreOption go to the context menu of the "more" button, the others are items
    let additional: Vec<&Command> = commands.iter().filter(|c| c.as_more).collect();
    let items: Vec<&Command> = commands.iter().filter(|c| !c.as_more).collect();

    cx.w.add_attr("id", id);
    cx.w.add_attr("class", &format!("{css} ToolBar"));
    cx.w.add_attr("role", "toolbar");
    cx.w.render_begin_tag("div");
    let mut js_items: Vec<String> = Vec::new();
    let mut first_visible = usize::MAX;
    for (i, m) in items.iter().enumerate() {
        let independent = m.selection_independent();
        let visible = m.visible && (independent || !m.hide_on_disable);
        if visible && i < first_visible {
            first_visible = i;
        }
        if i > 0 {
            cx.w.add_attr("class", "ToolBarItem  ToolBarSeparator");
            if !visible || first_visible >= i {
                cx.w.add_style("display", "none");
            }
            cx.w.render_begin_tag("div");
            cx.w.render_end_tag();
            js_items.push("new ToolBarItem()".to_owned());
        }
        match m.kind {
            Kind::DropDown => {
                let menu_id = format!("{id}_{}_DropDown", m.name);
                let item_id = format!("{id}_{}", m.name);
                let mut cls = String::from("ToolBarItem  SplitButton");
                if !m.group.is_empty() {
                    cls.push(' ');
                    cls.push_str(&m.group);
                }
                cx.w.add_attr("id", &item_id);
                cx.w.add_attr("class", &cls);
                if !visible {
                    cx.w.add_style("display", "none");
                }
                cx.w.render_begin_tag("div");
                split_button(cx, m, &menu_id)?;
                cx.w.render_end_tag();
                let menu = format!(
                    "new ContextMenu($get('{menu_id}'),[{}])",
                    m.subs.iter().filter(|s| s.visible).map(Command::menu_item_js).collect::<Vec<_>>().join(",")
                );
                js_items.push(format!(
                    "new ToolBarSplitButton(\"{}\",{menu},\"{}\",{},\"{}\",{},\"{}\",{},\"{}\",{},{},\"{}\",\"{}\",\"{}\",\"{}\")",
                    m.default_name,
                    m.name,
                    bool_js(m.default_command),
                    m.selection,
                    m.handler_js(),
                    m.refresh,
                    m.condition_js(),
                    m.group,
                    bool_js(m.hide_on_disable),
                    bool_js(m.visible),
                    m.confirm_type,
                    js_encode(&m.single_msg),
                    js_encode(&m.detail_msg),
                    js_encode(&m.multi_msg)
                ));
            }
            Kind::InlineSearch => {
                let mut cls = String::from("ToolBarItem  ToolBarButton ToolBarButton InlineSearchBarCommand");
                if !m.group.is_empty() {
                    cls.push(' ');
                    cls.push_str(&m.group);
                }
                cx.w.add_attr("class", &cls);
                if !visible {
                    cx.w.add_style("display", "none");
                }
                cx.w.render_begin_tag("div");
                button_link(cx, m)?;
                cx.w.render_end_tag();
                js_items.push(m.move_button_js());
            }
            _ => {
                let mut cls = format!("ToolBarItem  ToolBarButton {}", if independent { "EnabledToolBarItem" } else { "DisabledToolBarItem" });
                if !m.group.is_empty() {
                    cls.push(' ');
                    cls.push_str(&m.group);
                }
                cx.w.add_attr("class", &cls);
                if !visible {
                    cx.w.add_style("display", "none");
                }
                cx.w.render_begin_tag("div");
                button_link(cx, m)?;
                cx.w.render_end_tag();
                js_items.push(m.button_js());
            }
        }
    }
    cx.w.render_end_tag();
    let mut d = Desc::default();
    d.raw("AdditionalItems", format!("[{}]", additional.iter().map(|m| m.menu_item_js()).collect::<Vec<_>>().join(",")));
    d.raw("Items", format!("[{}]", js_items.join(",")));
    create(cx, "ToolBar", &d, Some(id));
    Ok(())
}

/// The `<a>` of a `ToolBarButton` (`ToolBarButton.RenderChildren`): the sprite, then the text or the alternate text.
pub(super) fn button_link(cx: &mut Ctx, m: &Command) -> Res<()> {
    let clear = cx.theme("clear1x1.gif");
    let sprite = if !m.custom_sprite.is_empty() && m.sprite.is_empty() { Some(format!("CommandSprite {}", m.custom_sprite)) } else if m.sprite.is_empty() { None } else { Some(m.sprite.clone()) };
    let image_class = if !m.sprite.is_empty() { Some(m.sprite.clone()) } else if !m.custom_sprite.is_empty() { Some(m.custom_sprite.clone()) } else { None };
    let _ = sprite;
    if image_class.is_none() && m.text.is_empty() {
        return unsupported(format!("command {} has neither text nor image", m.name));
    }
    if image_class.is_some() && m.text.is_empty() {
        if m.image_alt.is_empty() {
            return unsupported(format!("command {}: ImageAltText must be set", m.name));
        }
        cx.w.add_attr("title", &m.image_alt);
    }
    cx.w.add_attr("class", "ToolBarButtonLnk");
    cx.w.add_attr("onclick", "javascript:return false;");
    cx.w.add_attr("role", "button");
    cx.w.add_attr_raw("href", &super::pickers::hash_href());
    cx.w.render_begin_tag("a");
    if let Some(ic) = &image_class {
        cx.w.add_attr("class", &format!("ToolBarImage {ic}"));
        cx.w.add_attr("title", if m.text.is_empty() { &m.image_alt } else { "" });
        cx.w.add_attr_raw("src", &clear);
        cx.w.add_attr("alt", if m.text.is_empty() { &m.image_alt } else { "" });
        cx.w.render_begin_tag("img");
        cx.w.render_end_tag();
    }
    let (txt, cls) = if !m.text.is_empty() { (m.text.clone(), "ToolBarButtonSpan") } else { (m.image_alt.clone(), "ToolBarButtonImageAlter") };
    if !txt.is_empty() {
        cx.w.add_attr("class", cls);
        cx.w.render_begin_tag("span");
        cx.w.write(&encode_text(&txt));
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    Ok(())
}

/// `ToolBarSplitButton.CreateChildControls`.
fn split_button(cx: &mut Ctx, m: &Command, menu_id: &str) -> Res<()> {
    let more = cx.env.string("Strings", "More")?;
    let clear = cx.theme("clear1x1.gif");
    let default_cmd = m.subs.iter().find(|s| !m.default_name.is_empty() && s.name == m.default_name);
    let need = if default_cmd.is_none() { 1 } else { 2 };
    let any_visible = m.subs.iter().any(|s| s.visible);
    let enabled_menu = m.subs.len() >= need && any_visible;
    let enabled_button = match default_cmd {
        Some(d) => d.selection_independent(),
        None => enabled_menu,
    };
    cx.w.add_attr("role", "presentation");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", if enabled_button { "EnabledButtonPart" } else { "DisabledButtonPart" });
    cx.w.render_begin_tag("td");
    cx.w.add_attr("class", "SplitButtonButtonPart");
    cx.w.render_begin_tag("div");
    button_link(cx, m)?;
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    if !m.hide_arrow {
        let (cell, img) = if enabled_menu { ("SplitButtonArrow EnabledSplitArrow", "EnabledArrow") } else { ("SplitButtonArrow DisabledSplitArrow", "DisabledArrow") };
        cx.w.add_attr("class", cell);
        cx.w.add_attr("align", "center");
        cx.w.render_begin_tag("td");
        cx.w.add_attr("title", &more);
        cx.w.add_attr("class", "ToolBarButtonLnk");
        cx.w.add_attr("role", "button");
        cx.w.add_attr("aria-haspopup", "true");
        cx.w.add_attr("onclick", "javascript:return false;");
        cx.w.add_attr_raw("href", &super::pickers::hash_href());
        cx.w.render_begin_tag("a");
        cx.w.add_attr("class", &format!(" SplitButtonImage {}", sprites::css_class(img).unwrap_or_default()));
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
    }
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    // the context menu
    cx.w.add_attr("id", menu_id);
    cx.w.add_attr("class", "hidden");
    cx.w.add_attr("role", "menu");
    cx.w.render_begin_tag("div");
    for s in m.subs.iter().filter(|s| s.visible) {
        if s.separator {
            cx.w.add_attr("class", "MenuSeparator");
            cx.w.render_begin_tag("div");
            cx.w.render_end_tag();
            continue;
        }
        let mut cls = String::from("MenuItem");
        if !s.selection_independent() {
            cls.push_str(" DisabledMenuItem");
        }
        let has_image = !s.sprite.is_empty();
        if !has_image {
            cls.push_str(" MenuItemNoImage");
        }
        cx.w.add_attr("class", &cls);
        cx.w.add_attr("role", "menuitem");
        cx.w.render_begin_tag("div");
        cx.w.add_attr("onclick", "javascript:return false;");
        cx.w.add_attr_raw("href", &super::pickers::hash_href());
        cx.w.render_begin_tag("a");
        if has_image {
            cx.w.add_attr("class", &format!("MenuItemImage {}", s.sprite));
            cx.w.add_attr("title", &s.image_alt);
            cx.w.add_attr_raw("src", &clear);
            cx.w.add_attr("alt", &s.image_alt);
            cx.w.render_begin_tag("img");
            cx.w.render_end_tag();
        }
        if !s.text.is_empty() {
            cx.w.add_attr("class", "MenuItemContent");
            cx.w.render_begin_tag("span");
            // lab (`TransportRules.slab`): the text of a menu item is encoded to numeric references beyond ASCII (`…` is `&#8230;`)
            let t: String = encode_text(&s.text).chars().map(|c| if (c as u32) > 255 { format!("&#{};", c as u32) } else { c.to_string() }).collect();
            cx.w.write(&t);
            cx.w.render_end_tag();
        }
        cx.w.render_end_tag();
        cx.w.render_end_tag();
    }
    cx.w.render_end_tag();
    Ok(())
}
