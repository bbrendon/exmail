//! The control tree, its construction from the parsed files (master/content merge, user controls, expression builders)
//! and the rendering of the generic `asp:` controls.
//!
//! ASP.NET: `TemplateParser`/`ControlBuilder` (tree), `MasterPage` merge, `NamingContainer` ids, the `ExpressionBuilder`s
//! of `ecp/Web.config` (`Strings`, `AppSettings`), `HtmlForm`/`Page.BeginFormRender`, the WebControl attribute order.

use super::authz::Roles;
use super::markup::{self, CodeKind, Element, Node};
use super::writer::{Writer, html_encode};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A page the engine cannot render. The page answers the control panel's "not found or no access" page and the reason is logged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsupported(pub String);

pub type Res<T> = Result<T, Unsupported>;

pub fn unsupported<T>(m: impl Into<String>) -> Res<T> {
    Err(Unsupported(m.into()))
}

impl From<markup::ParseError> for Unsupported {
    fn from(e: markup::ParseError) -> Self {
        Unsupported(format!("parse error: {e}"))
    }
}

/// The resource strings (`Strings`, `ClientStrings`, `OwaOptionStrings`) of the current culture. Slice 5
/// (`ex-ecp/src/resources.rs`) provides the real one.
pub trait StringTable {
    fn get(&self, table: &str, key: &str) -> Option<String>;
}

/// Everything about the request and the user that a page needs.
pub struct Env<'a> {
    pub client_dir: &'a Path,
    pub strings: &'a dyn StringTable,
    pub roles: &'a dyn Roles,
    /// `15.2.2562.57`
    pub build: &'a str,
    /// `en-US`
    pub culture: &'a str,
    /// The request path as the client sent it, without tenant: `/ecp/`, `/ecp/default.aspx`.
    pub path: &'a str,
    /// The raw query string.
    pub query: &'a str,
    /// `RbacPrincipal.Name`.
    pub user_name: &'a str,
    /// The canary of the user (the `ecpCanary` field of content pages).
    pub canary: &'a str,
    /// Random bytes for `__VIEWSTATE`.
    pub random: &'a dyn Fn(usize) -> Vec<u8>,
    /// Data a control asks the DDI service for while it renders (`PowerShellResults` JSON, or `None`: the client then asks itself).
    /// `(kind, service query, a, b)`: `GetObjectOnDemand` of `ServiceUrl.GetObjectOnDemand(identity, workflow)` with the query
    /// `schema=MailboxService`, `a` the workflow and `b` the identity; `GetList` of `ServiceUrl.GetList(null, sort)` with the query
    /// `schema=X&workflow=Y`, `a` the sort property and `b` the direction.
    pub preload: &'a dyn Fn(&str, &str, &str, &str) -> Option<String>,
}

/// No preloaded data.
#[cfg(test)]
pub fn no_preload(_: &str, _: &str, _: &str, _: &str) -> Option<String> {
    None
}

impl Env<'_> {
    pub fn query_value(&self, name: &str) -> Option<String> {
        form_urlencoded::parse(self.query.as_bytes()).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.into_owned())
    }

    pub fn string(&self, table: &str, key: &str) -> Res<String> {
        self.strings.get(table, key).map_or_else(|| unsupported(format!("string {table}.{key} not available")), Ok)
    }

    pub fn is_rtl(&self) -> bool {
        let l = self.culture.to_ascii_lowercase();
        ["ar", "he", "fa", "ur", "dv", "ps", "syr", "yi"].iter().any(|p| l == *p || l.starts_with(&format!("{p}-")))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum K {
    Text(String),
    Code(CodeKind, String),
    Head,
    Title,
    Meta,
    Form,
    Panel,
    Literal,
    Label,
    HyperLink,
    TextBox,
    CheckBox,
    Button,
    HiddenField,
    ThemedImage,
    Placeholder,
    Content,
    User,
    ScriptManager,
    EcpProfile,
    ModalDialog,
    ModalPopup,
    EcpApplication,
    DropDownButton,
    NavHelp,
    Navigation,
    CmdLog,
    PerfMonitor,
    /// A control of slice 7 (`slab.rs`, `cmds.rs`): the lower-cased tag name (`ecp:listview`, `columns`).
    Ext(String),
}

#[derive(Debug, Clone)]
pub struct Ctl {
    pub k: K,
    pub id: Option<String>,
    /// The client id (`feedbackCtrl_txtEmail`).
    pub cid: String,
    pub attrs: Vec<(String, String)>,
    pub kids: Vec<Ctl>,
    pub visible: bool,
}

impl Ctl {
    fn new(k: K) -> Ctl {
        Ctl { k, id: None, cid: String::new(), attrs: Vec::new(), kids: Vec::new(), visible: true }
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut Ctl> {
        if self.id.as_deref() == Some(id) {
            return Some(self);
        }
        self.kids.iter_mut().find_map(|c| c.find_mut(id))
    }
}

/// What the build needs of the environment.
pub struct Builder<'a> {
    pub env: &'a Env<'a>,
    pub app: &'a HashMap<String, String>,
    pub nodes: usize,
    /// The first `ctlNN` of the content of a `PropertyPageSheet`: 7 on a `BaseForm` page, 0 on a page that is not one (`EcpContentPage`; lab
    /// `bulkeditmailbox.aspx`).
    pub sheet_start: u32,
}

#[cfg(test)]
thread_local! {
    /// Tests only: an unknown control becomes an empty `unsupported` node (it keeps its auto id) instead of refusing the page,
    /// so a golden test can compare the sections that are ported.
    pub static LENIENT: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    pub static LENIENT_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn lenient(tag: &str) -> bool {
    let on = LENIENT_ON.with(std::cell::Cell::get);
    if on {
        LENIENT.with(|l| l.borrow_mut().push(tag.to_owned()));
    }
    on
}
#[cfg(not(test))]
fn lenient(_: &str) -> bool {
    false
}

const MAX_INCLUDE_DEPTH: usize = 8;

/// A parsed file with its directives.
pub struct Doc {
    pub nodes: Vec<Node>,
    /// `nodes` as a user control uses them: ASP.NET leaves out a literal of only white space in front of a directive.
    pub control_nodes: Vec<Node>,
    pub kind: String,
    pub directives: Vec<(String, Vec<(String, String)>)>,
}

impl Doc {
    pub fn directive(&self, name: &str) -> Option<&Vec<(String, String)>> {
        self.directives.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, a)| a)
    }

    pub fn directive_attr(&self, name: &str, attr: &str) -> Option<&str> {
        self.directive(name).and_then(|a| a.iter().find(|(k, _)| k.eq_ignore_ascii_case(attr))).map(|(_, v)| v.as_str())
    }
}

/// Reads and parses a file below the client directory. `rel` is `~/x/y.aspx`-style without the `~/`.
pub fn load_doc(dir: &Path, rel: &str) -> Res<Doc> {
    let path = resolve(dir, rel).ok_or_else(|| Unsupported(format!("file not found: {rel}")))?;
    let meta = std::fs::metadata(&path).map_err(|_| Unsupported(format!("file not found: {rel}")))?;
    if !meta.is_file() || meta.len() as usize > markup::MAX_FILE {
        return unsupported(format!("file unusable: {rel}"));
    }
    let bytes = std::fs::read(&path).map_err(|_| Unsupported(format!("cannot read {rel}")))?;
    let text = String::from_utf8(bytes).map_err(|_| Unsupported(format!("not UTF-8: {rel}")))?;
    let all = markup::parse(&text)?;
    let all_again = all.clone();
    let mut nodes = Vec::new();
    let mut directives = Vec::new();
    let mut kind = String::new();
    for n in all {
        match n {
            Node::Directive(name, attrs) => {
                if kind.is_empty() && matches!(name.to_ascii_lowercase().as_str(), "page" | "control" | "master") {
                    kind = name.to_ascii_lowercase();
                }
                directives.push((name, attrs));
            }
            other => nodes.push(other),
        }
    }
    let mut control_nodes: Vec<Node> = Vec::new();
    for n in all_again {
        if matches!(n, Node::Directive(..)) {
            // a literal of only white space in front of a directive is dropped (lab: `GroupDetails.ascx`)
            if matches!(control_nodes.last(), Some(Node::Text(t)) if t.trim().is_empty()) {
                control_nodes.pop();
            }
        } else {
            control_nodes.push(n);
        }
    }
    Ok(Doc { nodes, control_nodes, kind, directives })
}

/// Case-insensitive path resolution below `dir` (Windows file names), refusing `..` and absolute parts.
pub fn resolve(dir: &Path, rel: &str) -> Option<PathBuf> {
    let mut cur = dir.to_path_buf();
    for seg in rel.trim_start_matches("~/").trim_start_matches('/').split('/').filter(|s| !s.is_empty()) {
        if seg == ".." || seg == "." || seg.contains('\\') || seg.contains('\0') {
            return None;
        }
        let exact = cur.join(seg);
        if exact.exists() {
            cur = exact;
            continue;
        }
        let found = std::fs::read_dir(&cur).ok()?.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(seg))?;
        cur = found.path();
    }
    Some(cur)
}

impl Builder<'_> {
    fn count(&mut self) -> Res<()> {
        self.nodes += 1;
        if self.nodes > markup::MAX_NODES * 2 {
            return unsupported("page too large");
        }
        Ok(())
    }

    /// Builds the controls of `doc`. `registers` are the `<%@ Register %>` tags of the document: (prefix, tag name) -> source.
    pub fn build_doc(&mut self, doc: &Doc, prefix: &str, auto: &mut u32, depth: usize) -> Res<Vec<Ctl>> {
        if depth > MAX_INCLUDE_DEPTH {
            return unsupported("user controls nested too deep");
        }
        // `<%@ Register %>` may also sit inside a `Content` element (`Security/BlockOrAllow.aspx`): ASP.NET registers it for the whole file
        let mut nested: Vec<(String, Vec<(String, String)>)> = Vec::new();
        fn nested_registers(nodes: &[Node], out: &mut Vec<(String, Vec<(String, String)>)>, depth: usize) {
            for n in nodes {
                match n {
                    Node::Directive(name, attrs) => out.push((name.clone(), attrs.clone())),
                    Node::Element(e) if depth < 8 => nested_registers(&e.children, out, depth + 1),
                    _ => {}
                }
            }
        }
        nested_registers(&doc.nodes, &mut nested, 0);
        let regs: Vec<(String, String, String)> = doc
            .directives
            .iter()
            .chain(nested.iter())
            .filter(|(n, _)| n.eq_ignore_ascii_case("register"))
            .filter_map(|(_, a)| {
                let get = |k: &str| a.iter().find(|(x, _)| x.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
                Some((get("TagPrefix")?, get("TagName")?, get("Src")?))
            })
            .collect();
        self.build_nodes(&doc.nodes, prefix, auto, &regs, depth)
    }

    /// A user control's markup: `build_doc` over the nodes without the white space around the directives.
    fn build_user_control(&mut self, doc: &Doc, prefix: &str, auto: &mut u32, depth: usize) -> Res<Vec<Ctl>> {
        let trimmed = Doc { nodes: doc.control_nodes.clone(), control_nodes: Vec::new(), kind: doc.kind.clone(), directives: doc.directives.clone() };
        self.build_doc(&trimmed, prefix, auto, depth)
    }

    fn build_nodes(&mut self, nodes: &[Node], prefix: &str, auto: &mut u32, regs: &[(String, String, String)], depth: usize) -> Res<Vec<Ctl>> {
        let mut out = Vec::new();
        for n in nodes {
            self.count()?;
            match n {
                Node::Text(t) => out.push(Ctl::new(K::Text(t.clone()))),
                Node::Code(kind, body) => out.push(Ctl::new(K::Code(*kind, body.clone()))),
                Node::Directive(..) => {}
                Node::Element(e) => out.push(self.build_element(e, prefix, auto, regs, depth)?),
            }
        }
        Ok(out)
    }

    fn build_element(&mut self, e: &Element, prefix: &str, auto: &mut u32, regs: &[(String, String, String)], depth: usize) -> Res<Ctl> {
        let mut tag = e.tag.to_ascii_lowercase();
        // The wizard's steps for a linked mailbox (`LinkedMailboxCommon.ascx`): this server has no linked mailboxes, so their
        // radio button and steps are left out (see `codebehind::connect_mailbox_wizard`).
        if tag == "ecp:lmc" && self.env.path.to_ascii_lowercase().ends_with("/usersgroups/connectmailboxwizard.aspx") {
            return Ok(Ctl::new(K::Text(String::new())));
        }
        // `EditRetentionPolicyTagProperties : PropertyPageSheet` (its `OnPreRender` is in `codebehind`)
        if tag == "ecp:editretentionpolicytagproperties" {
            tag = "ecp:propertypagesheet".to_owned();
        }
        let (k, src) = match tag.as_str() {
            "head" => (K::Head, None),
            "title" => (K::Title, None),
            "meta" => (K::Meta, None),
            "form" => (K::Form, None),
            "asp:panel" => (K::Panel, None),
            "asp:literal" => (K::Literal, None),
            "asp:label" => (K::Label, None),
            "asp:hyperlink" => (K::HyperLink, None),
            "asp:textbox" => (K::TextBox, None),
            "asp:checkbox" => (K::CheckBox, None),
            "asp:button" => (K::Button, None),
            "asp:hiddenfield" => (K::HiddenField, None),
            "asp:contentplaceholder" => (K::Placeholder, None),
            "asp:content" => (K::Content, None),
            "ajaxtoolkit:toolkitscriptmanager" => (K::ScriptManager, None),
            "ajaxtoolkit:modalpopupextender" => (K::ModalPopup, None),
            "ecp:ecpprofile" => (K::EcpProfile, None),
            "ecp:modaldialog" => (K::ModalDialog, None),
            "ecp:ecpapplication" => (K::EcpApplication, None),
            "ecp:dropdownbutton" => (K::DropDownButton, None),
            "ecp:navigationhelpcontrol" => (K::NavHelp, None),
            "ecp:navigation" => (K::Navigation, None),
            "ecp:cmdlogctrl" => (K::CmdLog, None),
            "ecp:perfmonitor" => (K::PerfMonitor, None),
            "ecp:themedimage" => (K::ThemedImage, None),
            // a `Properties` with a script type of its own (`AutomaticRepliesProperties`): see `options::properties_subtype`
            "ecp:automaticrepliesproperties" | "ecp:viewaccountproperties" | "ecp:readingpaneproperties" | "ecp:deviceaccessruleproperties" | "ecp:calendarappearanceproperties" | "ecp:calendarworkflowproperties" | "ecp:regionalproperties" | super::delivery::DETAIL_TAG | super::delivery_pages::REPORT_TAG => (K::Ext("ecp:properties".to_owned()), None),
            other if super::slab::known(other) || super::dialog::known(other) || super::options::known(other) || super::perm::known(other) || super::inboxrules_ui::known(other) || super::rules::known(other) || super::walkctl::known(other) || super::pickers::known(other) || super::morectl::known(other) || super::delivery_pages::known(other) || super::dockpanel::known(other) => (K::Ext(other.to_owned()), None),
            other if !regs.iter().any(|(p, t, _)| format!("{}:{}", p.to_ascii_lowercase(), t.to_ascii_lowercase()) == other) && lenient(&e.tag) => (K::Ext("unsupported".to_owned()), None),
            other => {
                let reg = regs.iter().find(|(p, t, _)| format!("{}:{}", p.to_ascii_lowercase(), t.to_ascii_lowercase()) == other);
                match reg {
                    Some((_, _, src)) => (K::User, Some(src.clone())),
                    None => return unsupported(format!("unknown control <{}>", e.tag)),
                }
            }
        };
        let mut c = Ctl::new(k);
        if e.tag.eq_ignore_ascii_case("ecp:automaticrepliesproperties") {
            c.attrs.push((super::options::SUBTYPE.to_owned(), "AutomaticRepliesProperties".to_owned()));
        } else if e.tag.eq_ignore_ascii_case("ecp:viewaccountproperties") {
            c.attrs.push((super::options::SUBTYPE.to_owned(), "ViewAccountProperties".to_owned()));
        }
        if e.tag.eq_ignore_ascii_case("ecp:readingpaneproperties") {
            c.attrs.push((super::options::SUBTYPE.to_owned(), "ReadingPaneProperties".to_owned()));
        }
        if e.tag.eq_ignore_ascii_case("ecp:calendarappearanceproperties") {
            c.attrs.push((super::options::SUBTYPE.to_owned(), super::calendar_ui::APPEARANCE.to_owned()));
        }
        if e.tag.eq_ignore_ascii_case("ecp:calendarworkflowproperties") {
            c.attrs.push((super::options::SUBTYPE.to_owned(), super::calendar_ui::WORKFLOW.to_owned()));
        }
        if e.tag.eq_ignore_ascii_case("ecp:regionalproperties") {
            c.attrs.push((super::options::SUBTYPE.to_owned(), super::regional_ui::SUBTYPE.to_owned()));
        }
        if e.tag.eq_ignore_ascii_case(super::delivery::DETAIL_TAG) {
            c.attrs.push((super::options::SUBTYPE.to_owned(), super::delivery::DETAIL.to_owned()));
        }
        if e.tag.eq_ignore_ascii_case(super::delivery_pages::REPORT_TAG) {
            c.attrs.push((super::options::SUBTYPE.to_owned(), super::delivery_pages::REPORT.to_owned()));
        }
        if e.tag.eq_ignore_ascii_case("ecp:deviceaccessruleproperties") {
            c.attrs.push((super::options::SUBTYPE.to_owned(), "DeviceAccessRuleProperties".to_owned()));
        }
        // `ID`, expressions
        // ASP.NET's generated build method sets the plain attributes in source order, then the ones that are `<%$ ... %>`
        // expressions (lab: `HiddenLabelBrowseText` of `EcpSingleSelect` follows `data-Value`)
        let mut late: Vec<(String, String)> = Vec::new();
        for (name, raw) in &e.attrs {
            let v = self.resolve_value(raw)?;
            let target = if raw.trim_start().starts_with("<%$") {
                &mut late
            } else {
                &mut c.attrs
            };
            match v {
                Some(v) => {
                    if name.eq_ignore_ascii_case("id") {
                        c.id = Some(v);
                    } else {
                        target.push((name.clone(), v));
                    }
                }
                None => target.push((format!("{name}\u{0}null"), String::new())),
            }
        }
        c.attrs.append(&mut late);
        if c.id.is_none() && !matches!(c.k, K::Text(_) | K::Content | K::Placeholder) && !matches!(&c.k, K::Ext(t) if super::slab::no_auto_id(t) && super::dialog::no_auto_id(t) && super::options::no_auto_id(t) && super::rules::no_auto_id(t) && super::walkctl::no_auto_id(t) && super::dockpanel::no_auto_id(t)) {
            c.cid = format!("{prefix}ctl{:02}", *auto);
            *auto += 1;
            c.id = None;
        } else if let Some(id) = &c.id {
            c.cid = format!("{prefix}{id}");
        }
        // naming containers: the children's client ids are prefixed
        let (child_prefix, mut child_auto): (String, u32) = match &c.k {
            // lab (`NewMailboxOnPremises.aspx`): the first control without an ID in the `Content` of a property page sheet is `ctl07`
            // (accepted domain pages: `ctl02`/`ctl04` of the lab captures, taken per page)
            K::Ext(t) if (t == "ecp:propertypagesheet" || t == "ecp:sdopropertysheet") && super::mailflow::content_auto_start(self.env.path).is_some() => (format!("{}_", c.cid), super::mailflow::content_auto_start(self.env.path).unwrap_or(7)),
            K::Ext(t) if t == "ecp:sdopropertysheet" => (format!("{}_", c.cid), 0),
            // (lab: `NewMailUser.aspx` `ctl03`, `NewResourceMailboxMaster.master` `ctl02`: the start differs per sheet; the rule behind it is
            // not known, so the sheets seen are listed)
            K::Ext(t) if t == "ecp:propertypagesheet" || t == "ecp:wizardformsheet" => (format!("{}_", c.cid), match c.id.as_deref() {
                Some("NewMailUser") => 3,
                Some("NewRoomMailboxWizard") => 2,
                // lab (`ColumnChooserDialog.aspx`, a sheet without a `ServiceUrl`): the panel in its `Content` is `ctl01`, after one literal
                Some("ExportPro") => 1,
                _ => self.sheet_start,
            }),
            K::User | K::DropDownButton | K::NavHelp | K::ModalDialog | K::Placeholder => (format!("{}_", c.cid), 0),
            // lab (`New/EditDeviceAccessRule.aspx`): the first control without an ID in the `Content` of the pane is `ctl01` (the rule behind
            // the skipped `ctl00` is not known; listed like the sheets above)
            K::Ext(t) if super::options::is_container(t) => (super::options::child_prefix(t, &c.cid, prefix), match c.id.as_deref() {
                // lab (`ViewDistributionGroup.aspx` for a browser): the `DetailsTable` of the pane's content is `ctl03`
                Some("ViewDistributionGroups") => 3,
                _ => u32::from(c.attr(super::options::SUBTYPE) == Some("DeviceAccessRuleProperties")),
            }),
            K::Ext(t) if super::slab::is_container(t) || super::pickers::is_container(t) || super::dockpanel::is_container(t) => (format!("{}_", c.cid), 0),
            K::Ext(t) if super::dialog::is_container(t) => (format!("{}{}", c.cid, super::dialog::container_suffix(t)), u32::from(t == "asp:loginview")),
            // lab (`NewRoomMailbox.aspx`): the first control without an ID in the content of `NewResourceMailboxMaster.master`'s second place
            // holder is `ctl01` (one id is used by something the markup does not show; the rule is not known)
            K::Content => (
                format!("{}_", c.attr("ContentPlaceHolderID").unwrap_or_default()),
                u32::from(c.attr("ContentPlaceHolderID") == Some("GeneralSettingsPlaceHolder")) + super::connectors::content_auto_start(self.env.path),
            ),
            _ => (prefix.to_owned(), *auto),
        };
        let own_container = matches!(&c.k, K::User | K::DropDownButton | K::NavHelp | K::ModalDialog | K::Placeholder | K::Content) || matches!(&c.k, K::Ext(t) if super::slab::is_container(t) || super::dialog::is_container(t) || super::options::is_container(t) || super::pickers::is_container(t) || super::dockpanel::is_container(t));
        if let Some(src) = src {
            let doc = load_doc(self.env.client_dir, src.trim_start_matches("~/"))?;
            // an `.ascx` without a `Control` directive is a user control all the same (`bulkeditbottomfull.ascx`)
            if doc.kind != "control" && !(doc.kind.is_empty() && src.to_ascii_lowercase().ends_with(".ascx")) {
                return unsupported(format!("{src} is not a user control"));
            }
            let sattrs = super::options::slab_directive(self, &doc)?;
            let no_access = sattrs.iter().any(|(k, v)| k.eq_ignore_ascii_case("Roles") && !v.is_empty() && !self.env.roles.is_in_any_role(v));
            let slab_attrs = sattrs.clone();
            c.attrs.extend(sattrs);
            if !no_access {
                c.kids = self.build_user_control(&doc, &child_prefix, &mut child_auto, depth + 1)?;
                if let Some(class) = doc.directive_attr("Control", "Inherits") {
                    super::calendar_ui::on_load(self, class, &mut c.kids)?;
                    // The code behind of the recipient and connector slabs (`DistributionGroupsSlabControl.OnLoad`) when a page holds the slab in its table
                    if super::options::is_recipient_slab(class) || super::connectors::slab_class(class) {
                        super::slabcode::on_load(self.env, class, &slab_attrs, &mut c.kids)?;
                    } else {
                        // the list view's own `OnLoad`, whatever the slab's class
                        super::servers::vdir_on_load(self.env, &mut c.kids)?;
                    }
                }
            }
        } else {
            c.kids = self.build_nodes(&e.children, &child_prefix, &mut child_auto, regs, depth + 1)?;
        }
        // `PropertyPageSheet.CreateChildControls`: its `Content` template lives in the `contentContainer` naming container
        if matches!(&c.k, K::Ext(t) if t == "ecp:propertypagesheet" || t == "ecp:sdopropertysheet" || t == "ecp:wizardformsheet") {
            let (old, new) = (format!("{}_", c.cid), format!("{}_contentContainer_", c.cid));
            for k in c.kids.iter_mut().filter(|k| matches!(&k.k, K::Ext(t) if t == "content")) {
                reprefix(k, &old, &new);
            }
        }
        if matches!(&c.k, K::Ext(t) if t == "ecp:properties") {
            let (old, new) = (format!("{prefix}contentContainer_"), prefix.to_owned());
            for k in c.kids.iter_mut().filter(|k| matches!(&k.k, K::Ext(t) if t == "sections")) {
                reprefix(k, &old, &new);
            }
        }
        if !own_container {
            *auto = child_auto;
        }
        Ok(c)
    }

    /// `<%$ Strings:Key %>`, `<%$ AppSettings:Key %>`, `<%# ... %>` inside an attribute value. `None`: the expression has no value
    /// (a missing `AppSettings` key); the attribute is then not set.
    pub fn resolve_value(&self, raw: &str) -> Res<Option<String>> {
        let t = raw.trim();
        if let Some(inner) = t.strip_prefix("<%$").and_then(|r| r.strip_suffix("%>")) {
            let inner = inner.trim();
            let Some((prefix, name)) = inner.split_once(':') else { return unsupported(format!("expression {inner}")) };
            let name = name.trim();
            return match prefix.trim().to_ascii_lowercase().as_str() {
                "strings" => {
                    let parts: Vec<&str> = name.split('.').collect();
                    let (table, key) = match parts.as_slice() {
                        [g, k] if !g.is_empty() && !k.is_empty() => match *g {
                            "Client" => ("ClientStrings", *k),
                            "OwaOption" => ("OwaOptionStrings", *k),
                            "OwaOptionClient" => ("OwaOptionClientStrings", *k),
                            other => return unsupported(format!("Strings expression group {other}")),
                        },
                        _ => ("Strings", name),
                    };
                    Ok(Some(self.env.string(table, key)?))
                }
                "appsettings" => Ok(self.app.get(&name.to_ascii_lowercase()).cloned()),
                "regex" => super::options::common_regex(name).map(|r| Some(r.to_owned())).ok_or_else(|| Unsupported(format!("regex {name}"))),
                "dynamicvalue" => super::bulk::dynamic_value(self.env, name).map(Some),
                other => unsupported(format!("expression builder {other}")),
            };
        }
        if t.starts_with("<%#") {
            return match super::code::normalize(&t[3..t.len().saturating_sub(2)]).as_str() {
                "ThemeResource.ApplicationVersion" => Ok(Some(self.env.build.to_owned())),
                "ThemeResource.ScriptPath" => Ok(Some(format!("/ecp/{}/scripts/", self.env.build))),
                "OrganizationCache.EntTargetDeliveryDomain" => Ok(self.target_delivery_domain()),
                // Not a data center, so `AppendQueryParameter(<CrossPremiseUrlFormat>, "ov", "1")`;
                // `OrganizationCache.LoadCrossPremiseUrl` leaves the URL format empty unless the org's `ServiceInstance` is `0` or `1` (a hybrid org,
                // which exmail is not): the lab answers `?ov=1`
                "CrossPremiseUtil.OnPremiseLinkToOffice365" | "CrossPremiseUtil.OnPremiseLinkToOffice365WorldWide" | "CrossPremiseUtil.OnPremiseLinkToOffice365Gallatin" => Ok(Some("?ov=1".to_owned())),
                other => unsupported(format!("data binding {other}")),
            };
        }
        if raw.contains("<%") {
            return unsupported("code block in an attribute of a control");
        }
        Ok(Some(raw.to_owned()))
    }
}

impl Builder<'_> {
    fn target_delivery_domain(&self) -> Option<String> {
        if !self.env.roles.is_in_role("Get-RemoteDomain") {
            return None;
        }
        let answer = (self.env.preload)("GetList", "schema=RemoteDomains", "", "0")?;
        let v: serde_json::Value = serde_json::from_str(&answer).ok()?;
        v.get("Output")?.as_array()?.iter().take(1000).find(|r| r.get("TargetDeliveryDomain").and_then(serde_json::Value::as_bool) == Some(true)).and_then(|r| r.get("DomainName")?.as_str().map(str::to_owned))
    }
}

pub(super) fn reprefix(c: &mut Ctl, old: &str, new: &str) {
    if let Some(rest) = c.cid.strip_prefix(old) {
        c.cid = format!("{new}{rest}");
    }
    for k in &mut c.kids {
        reprefix(k, old, new);
    }
}

/// The merge of a content page into its master: each `asp:Content` replaces the children of the placeholder it names.
pub fn merge_master(master: &mut [Ctl], contents: Vec<Ctl>) -> Res<()> {
    fn walk(c: &mut Ctl, content: &mut Vec<Ctl>) {
        if c.k == K::Placeholder {
            let id = c.id.clone().unwrap_or_default();
            if let Some(pos) = content.iter().position(|x| x.attr("ContentPlaceHolderID").is_some_and(|v| v == id)) {
                let mut ct = content.remove(pos);
                // the content was built for a placeholder at the top of its master (`<id>_`); a placeholder nested in a
                // naming container (a section of the properties dialog) has the longer client id
                let (old, new) = (format!("{id}_"), format!("{}_", c.cid));
                if old != new {
                    for k in &mut ct.kids {
                        reprefix(k, &old, &new);
                    }
                }
                c.kids = ct.kids;
            }
        }
        for k in &mut c.kids {
            walk(k, content);
        }
    }
    let mut left: Vec<Ctl> = contents.into_iter().filter(|c| c.k == K::Content).collect();
    for c in master.iter_mut() {
        walk(c, &mut left);
    }
    if let Some(c) = left.first() {
        return unsupported(format!("content for unknown placeholder {}", c.attr("ContentPlaceHolderID").unwrap_or("")));
    }
    Ok(())
}

/// `HtmlTextWriter` attribute from markup: `style` is raw and last.
pub fn add_markup_attrs(w: &mut Writer, c: &Ctl, skip: &[&str]) {
    let mut style = None;
    for (k, v) in &c.attrs {
        if k.contains('\u{0}') || skip.iter().any(|s| s.eq_ignore_ascii_case(k)) {
            continue;
        }
        if k.eq_ignore_ascii_case("style") {
            style = Some(v.clone());
            continue;
        }
        if k.eq_ignore_ascii_case("cssclass") || k.eq_ignore_ascii_case("text") {
            continue;
        }
        if k.eq_ignore_ascii_case("href") || k.eq_ignore_ascii_case("src") {
            w.add_attr_raw(k, v);
        } else {
            w.add_attr(k, v);
        }
    }
    if let Some(s) = style {
        w.add_attr_raw("style", &s);
    }
}

/// Text of the literal children of a control (`<asp:HyperLink>text</asp:HyperLink>`), else its `Text` attribute.
pub fn text_of(c: &Ctl) -> String {
    c.attr("Text").map(str::to_owned).unwrap_or_else(|| c.kids.iter().filter_map(|k| if let K::Text(t) = &k.k { Some(t.as_str()) } else { None }).collect())
}

pub fn encode_text(s: &str) -> String {
    html_encode(s)
}
