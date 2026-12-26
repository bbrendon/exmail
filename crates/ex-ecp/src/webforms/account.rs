//! The controls of the Account page of the user options (`PersonalSettings/ViewAccount.ascx`): `DownloadedImage` (the profile photo) and
//! `PopupLauncher` (the "Edit information" and protocol settings links), plus the helpers `ViewAccountProperties` needs.
//! Ported from `Microsoft.Exchange.Management.ControlPanel.WebControls` (`DownloadedImage`, `PopupLauncher`) and
//! `Microsoft.Exchange.Management.ControlPanel` (`ViewAccountProperties`, `ImageUrlBinding`, `EcpUrl.AppendQueryParameter`).
//! Trace: `analysis/112-ecp-options-trace.md` section 11.

use super::ecp::{Desc, create};
use super::engine::{Ctl, K, Res, unsupported};
use super::render::Ctx;

pub const TAGS: [&str; 2] = ["ecp:downloadedimage", "ecp:popuplauncher"];

/// The script type of the pane of the Account page.
pub const SUBTYPE: &str = "ViewAccountProperties";

/// The attribute the pane puts on a launcher: the client id of its target element and of its owner control.
const TARGET: &str = "\u{1}Target";
const OWNER: &str = "\u{1}Owner";

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:downloadedimage" => downloaded_image(cx, c),
        // a launcher the Account page did not prepare (`prepare_launchers`) is the one of the mobile pages (slice 11c)
        _ if c.attr(TARGET).is_none() => super::mobile::render(cx, c, tag),
        _ => popup_launcher(cx, c),
    }
}

/// `DownloadedImage : Image` (a client script resource `DownloadedImage`, no script control of its own): `img` with its id, class and an
/// empty `src` (the bound `ImageUrlBinding` sets it on the client).
fn downloaded_image(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    cx.w.add_attr("id", &c.cid);
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    cx.w.add_attr("src", c.attr("ImageUrl").unwrap_or(""));
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "imageurl", "readonly", "src"]);
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    Ok(())
}

/// `PopupLauncher : ExtenderControlBase`: no markup; the behavior on the target element opens `NavigationUrl` in a dialog.
fn popup_launcher(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    for (k, _) in &c.attrs {
        if !matches!(k.to_ascii_lowercase().as_str(), "runat" | "id" | "targetcontrolid" | "navigationurl" | "ownercontrolid" | "width" | "height") && k != TARGET && k != OWNER && !k.contains('\u{0}') {
            return unsupported(format!("PopupLauncher attribute {k}"));
        }
    }
    let (Some(target), Some(owner)) = (c.attr(TARGET), c.attr(OWNER)) else { return unsupported("PopupLauncher without a target or an owner control") };
    let url = super::inputs::resolve_client_url(cx, c.attr("NavigationUrl").unwrap_or(""));
    // a launcher whose page the user may not open disables its target (`Util.MakeControlRbacDisabled`): not ported
    if !url.is_empty() && !cx.url_access(&url) {
        return unsupported("PopupLauncher to a page the user may not open");
    }
    let int = |n: &str, default: i64| -> Res<i64> {
        match c.attr(n) {
            None => Ok(default),
            Some(v) => v.trim().parse::<i64>().ok().filter(|n| (0..=100_000).contains(n)).map_or_else(|| unsupported(format!("PopupLauncher {n}")), Ok),
        }
    };
    let mut d = Desc::default();
    let h = int("Height", 564)?;
    if h != 564 {
        d.raw("Height", h.to_string());
    }
    d.str("NavigationUrl", &url);
    let w = int("Width", 510)?;
    if w != 510 {
        d.raw("Width", w.to_string());
    }
    d.str("id", &c.cid);
    d.component("OwnerControl", owner);
    create(cx, "PopupLauncher", &d, Some(target));
    Ok(())
}

/// `ViewAccountProperties.OnPreRender`: every visible launcher below the pane gets `id=<executing user's identity>` in its url
/// (`EcpUrl.AppendQueryParameter`); its target element and owner control are resolved like `ExtenderControlBase` does (`FindControl`).
pub fn prepare_launchers(tree: &mut Ctl, owner_cid: &str, owner_id: &str, user: &str) -> Res<()> {
    let mut ids: Vec<(String, String)> = Vec::new();
    collect(tree, &mut ids);
    visit(tree, &ids, owner_cid, owner_id, user)
}

fn collect(c: &Ctl, out: &mut Vec<(String, String)>) {
    if let Some(id) = &c.id {
        out.push((id.to_ascii_lowercase(), c.cid.clone()));
    }
    for k in &c.kids {
        collect(k, out);
    }
}

fn visit(c: &mut Ctl, ids: &[(String, String)], owner_cid: &str, owner_id: &str, user: &str) -> Res<()> {
    if !c.visible {
        return Ok(());
    }
    if matches!(&c.k, K::Ext(t) if t == "ecp:popuplauncher") {
        let t = c.attr("TargetControlID").unwrap_or("").to_ascii_lowercase();
        // the nearest control of that id: the one that shares the longest prefix of the client id
        let best = ids.iter().filter(|(id, _)| *id == t).max_by_key(|(_, cid)| cid.chars().zip(c.cid.chars()).take_while(|(a, b)| a == b).count());
        let Some((_, target)) = best else { return unsupported("PopupLauncher target control not found") };
        let target = target.clone();
        if !c.attr("OwnerControlID").is_some_and(|o| o.eq_ignore_ascii_case(owner_id)) {
            return unsupported("PopupLauncher owner control other than the pane");
        }
        let url = c.attr("NavigationUrl").unwrap_or("").to_owned();
        let sep = if url.contains('?') { '&' } else { '?' };
        c.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("NavigationUrl"));
        c.attrs.push(("NavigationUrl".to_owned(), format!("{url}{sep}id={}", url_encode(user))));
        c.attrs.push((TARGET.to_owned(), target));
        c.attrs.push((OWNER.to_owned(), owner_cid.to_owned()));
    }
    for k in &mut c.kids {
        visit(k, ids, owner_cid, owner_id, user)?;
    }
    Ok(())
}

/// `HttpUtility.UrlEncode` of an identity (a GUID or an address).
fn url_encode(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'*' | b'(' | b')' => o.push(b as char),
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{b:02x}")),
        }
    }
    o
}

/// `LoginView` instantiates the template of the first role group the user is in and no other: the controls of the others do not exist
/// (the pane's bindings and launchers only see the matching ones).
pub fn prune_login_views(cx: &Ctx, c: &mut Ctl) {
    let is = |c: &Ctl, t: &str| matches!(&c.k, K::Ext(x) if x == t);
    if is(c, "asp:loginview") {
        for groups in c.kids.iter_mut().filter(|k| is(k, "rolegroups")) {
            let mut found = false;
            groups.kids.retain(|g| {
                if !is(g, "asp:rolegroup") {
                    return true;
                }
                if found {
                    return false;
                }
                found = cx.env.roles.is_in_any_role(g.attr("Roles").unwrap_or(""));
                found
            });
        }
    }
    for k in &mut c.kids {
        prune_login_views(cx, k);
    }
}
