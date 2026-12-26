//! `DockPanel2` with its `DockElement`s, and `ListSource`.
//!
//! Ported: panels docked to the top and
//! filling ones without `Borders` (what `ColumnChooserDialog.aspx` uses).

use super::ecp::{Desc, create};
use super::engine::{Ctl, K, Res, reprefix, unsupported};
use super::render::{Ctx, render as render_ctl, uid_in};

pub fn known(tag: &str) -> bool {
    matches!(tag, "ecp:dockpanel2" | "ecp:listsource" | "ecp:dockelement" | "panels")
}

/// The panel takes an automatic id (`ctlNN`); the ids of its elements and of the panels put between them are made in `render`.
pub fn no_auto_id(tag: &str) -> bool {
    tag != "ecp:dockpanel2"
}

/// The panel and its elements are naming containers.
pub fn is_container(tag: &str) -> bool {
    matches!(tag, "ecp:dockpanel2" | "ecp:dockelement")
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:dockpanel2" => dock_panel(cx, c),
        "ecp:listsource" => list_source(cx, c),
        _ => unsupported(format!("{tag} outside a DockPanel2")),
    }
}

thread_local! {
    /// The client ids of the `ListSource`s written so far: a list view of the same naming container reads from one of them.
    static SOURCES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The `ListSource` `name` of the naming container of the list view `list_cid`.
pub(super) fn source(list_cid: &str, name: &str) -> Option<String> {
    let want = format!("{}_{name}", list_cid.rsplit_once('_').map_or("", |(p, _)| p));
    SOURCES.with(|s| s.borrow().iter().rev().find(|x| x.eq_ignore_ascii_case(&want)).cloned())
}

/// `ListSource` of a page without a data source: a hidden input with an empty value.
fn list_source(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    for (k, _) in &c.attrs {
        if !matches!(k.to_ascii_lowercase().as_str(), "id" | "runat" | "mandatoryparam" | "data-value") {
            return unsupported(format!("ListSource attribute {k}"));
        }
    }
    cx.w.add_attr("id", &c.cid);
    // `ListSource.AddAttributesToRender`: `WebControl`'s own (the id, the page's attributes), then name, type and value
    super::engine::add_markup_attrs(&mut cx.w, c, &["id"]);
    cx.w.add_attr("name", &uid_in(cx, c));
    cx.w.add_attr("type", "hidden");
    cx.w.add_attr("value", "");
    cx.w.render_begin_tag("input");
    cx.w.render_end_tag();
    create(cx, "ListSource", &Desc::default(), Some(&c.cid));
    SOURCES.with(|s| {
        let mut s = s.borrow_mut();
        if s.len() >= 64 {
            s.remove(0);
        }
        s.push(c.cid.clone());
    });
    Ok(())
}

struct Element<'a> {
    top: bool,
    auto_size: bool,
    /// The prefix the engine gave the ids of the content.
    prefix: String,
    content: Vec<&'a Ctl>,
}

fn elements(c: &Ctl) -> Res<Vec<Element<'_>>> {
    let blank = |k: &Ctl| matches!(&k.k, K::Text(t) if t.trim().is_empty());
    let mut out = Vec::new();
    for panels in c.kids.iter().filter(|k| !blank(k)) {
        if !matches!(&panels.k, K::Ext(t) if t == "panels") {
            return unsupported(format!("DockPanel2 content other than Panels: {:?}", panels.k));
        }
        for e in panels.kids.iter().filter(|k| !blank(k)) {
            if !matches!(&e.k, K::Ext(t) if t == "ecp:dockelement") {
                return unsupported("Panels content other than DockElement");
            }
            for (k, _) in &e.attrs {
                if !matches!(k.to_ascii_lowercase().as_str(), "runat" | "dock" | "autosize") {
                    return unsupported(format!("DockElement attribute {k}"));
                }
            }
            let top = match e.attr("Dock") {
                None => false,
                Some(d) if d.eq_ignore_ascii_case("Fill") => false,
                Some(d) if d.eq_ignore_ascii_case("Top") => true,
                Some(d) => return unsupported(format!("DockElement Dock={d}")),
            };
            let auto_size = e.attr("AutoSize").is_some_and(|v| v.eq_ignore_ascii_case("true"));
            let content = e.kids.iter().filter(|k| !blank(k)).flat_map(|k| if matches!(&k.k, K::Ext(t) if t == "content") { k.kids.iter().collect() } else { vec![k] }).collect();
            out.push(Element { top, auto_size, prefix: format!("{}_", e.cid), content });
        }
    }
    Ok(out)
}

fn begin(cx: &mut Ctx, id: &str, class: &str, style: &str) {
    cx.w.add_attr("id", id);
    cx.w.add_attr("class", class);
    if !style.is_empty() {
        cx.w.add_attr_raw("style", style);
    }
    cx.w.render_begin_tag("div");
}

/// The panels docked to the top, then the filling one; each top panel puts what follows it into a "buddy" panel below it.
fn dock_panel(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let list = elements(c)?;
    match list.split_last() {
        Some((last, above)) if !last.top && above.iter().all(|e| e.top) => {}
        _ => return unsupported("DockPanel2 without one filling panel after the top ones"),
    }
    let class = format!("{} abs0 DockPanel2 DockElement", c.attr("CssClass").unwrap_or(""));
    begin(cx, &c.cid, &class, "");
    // ids: a container numbers the element and the buddy put into it in the order they are added
    let mut container = c.cid.clone();
    let mut buddies: Vec<String> = Vec::new();
    let mut open = 0;
    let count = list.len();
    let mut first = None;
    for (i, e) in list.into_iter().enumerate() {
        let id = format!("{container}_ctl00");
        first.get_or_insert_with(|| id.clone());
        let class = if e.top { " DockElement abs0 dpTop" } else { " DockElement abs0 " };
        begin(cx, &id, class, "border-width:0px 0px 0px 0px;");
        for item in &e.content {
            let mut item = (*item).clone();
            reprefix(&mut item, &e.prefix, &format!("{id}_"));
            render_ctl(cx, &item)?;
        }
        cx.w.render_end_tag();
        let mut d = Desc::default();
        if e.auto_size {
            d.bool("AutoSize", true);
        }
        if e.top {
            d.raw("Dock", "1");
        }
        if i + 1 < count {
            let buddy = format!("{container}_ctl01");
            d.component("FillPanel", &buddy);
            create(cx, "DockElement", &d, Some(&id));
            begin(cx, &buddy, " DockElement abs0 ", "top:;margin-top:2px;border-width:0px 0px 0px 0px;");
            open += 1;
            buddies.push(buddy.clone());
            container = buddy;
        } else {
            create(cx, "DockElement", &d, Some(&id));
        }
    }
    for _ in 0..open {
        cx.w.render_end_tag();
    }
    for buddy in buddies.into_iter().rev() {
        let mut d = Desc::default();
        d.component("ChildDockPanel", &format!("{buddy}_ctl00"));
        create(cx, "DockElement", &d, Some(&buddy));
    }
    cx.w.render_end_tag();
    let mut d = Desc::default();
    if let Some(f) = first {
        d.component("ChildDockPanel", &f);
    }
    create(cx, "DockPanel2", &d, Some(&c.cid));
    Ok(())
}
