//! Controls of the mobile pages (slice 11c): `IconButton`, `PopupLauncher` (the "Change" button of the ActiveSync access settings slab).
//! Ported from `Microsoft.Exchange.Management.ControlPanel.WebControls` (`IconButton`, `PopupLauncher`, `CommandSprite`).
//! Trace: `analysis/111-ecp-mobile-trace.md` slice 11c.

use super::ecp::{Desc, create};
use super::engine::{Ctl, Res, encode_text, unsupported};
use super::render::Ctx;

pub const TAGS: [&str; 2] = ["ecp:iconbutton", "ecp:popuplauncher"];

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:iconbutton" => icon_button(cx, c),
        _ => popup_launcher(cx, c),
    }
}

/// `IconButton : HtmlButton`: the sprite image (no image id: the blank image) and the label, `type="button"`, `data-TextTagName="span"`.
fn icon_button(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let (mut text, mut class) = (String::new(), if cx.browser.is_ie() { "btn" } else { "btn btnFF" }.to_owned());
    for (k, v) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" => {}
            "text" => text = v.clone(),
            "cssclass" | "class" => class = v.clone(),
            other => return unsupported(format!("IconButton attribute {other}")),
        }
    }
    icon_button_html(cx, &c.cid, &class, &text);
    Ok(())
}

/// The markup of an `IconButton`.
pub(super) fn icon_button_html(cx: &mut Ctx, id: &str, class: &str, text: &str) {
    cx.w.add_attr("id", id);
    cx.w.add_attr("class", class);
    cx.w.add_attr("type", "button");
    cx.w.add_attr("data-TextTagName", "span");
    cx.w.render_begin_tag("button");
    // CommandSprite without an image id: the blank sprite
    cx.w.add_attr("class", " ");
    cx.w.add_attr("title", "");
    let blank = cx.theme("clear1x1.gif");
    cx.w.add_attr_raw("src", &blank);
    cx.w.add_attr("alt", "");
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    cx.w.render_begin_tag("span");
    cx.w.write(&encode_text(text));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
}

/// `PopupLauncher : ExtenderControlBase`: no markup, the `PopupLauncher` component on its target.
fn popup_launcher(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let (mut url, mut owner, mut width, mut height, mut target) = (String::new(), String::new(), 510i32, 564i32, String::new());
    for (k, v) in &c.attrs {
        match k.to_ascii_lowercase().as_str() {
            "runat" => {}
            "navigationurl" => url = v.clone(),
            "ownercontrolid" => owner = v.clone(),
            "targetcontrolid" => target = v.clone(),
            "width" => width = v.trim().parse().map_err(|_| super::engine::Unsupported("PopupLauncher Width".into()))?,
            "height" => height = v.trim().parse().map_err(|_| super::engine::Unsupported("PopupLauncher Height".into()))?,
            other => return unsupported(format!("PopupLauncher attribute {other}")),
        }
    }
    let resolved = if url.is_empty() { String::new() } else { super::inputs::resolve_client_url(cx, &url) };
    if !url.is_empty() && !cx.url_access(&resolved) {
        // `Util.MakeControlRbacDisabled(TargetControl)`, `Enabled = false`: not ported
        return unsupported("PopupLauncher to a page the user has no access to");
    }
    // the ids of the extender, its target and the owner are children of the same naming container
    let own = c.id.as_deref().unwrap_or("");
    let container = c.cid.strip_suffix(own).unwrap_or("");
    let mut d = Desc::default();
    d.str("NavigationUrl", &resolved);
    if width != 510 {
        d.raw("Width", width.to_string());
    }
    if height != 564 {
        d.raw("Height", height.to_string());
    }
    d.str("id", &c.cid);
    if !owner.is_empty() {
        d.component("OwnerControl", &super::rules::owner_id(c, &owner));
    }
    create(cx, "PopupLauncher", &d, Some(&format!("{container}{target}")));
    Ok(())
}
