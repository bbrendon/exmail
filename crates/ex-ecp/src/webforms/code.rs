//! The closed list of code blocks the pages of the control panel use (analysis/95 section 0: about 25 shapes). A block is
//! normalized (whitespace, namespaces, the final `;`) and looked up; anything else is not executed: the page is refused.

use super::engine::{Res, unsupported};
use super::markup::CodeKind;
use super::render::Ctx;
use super::shell;

/// Collapses whitespace and drops the namespaces the original files spell out.
pub fn normalize(s: &str) -> String {
    let mut t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    for ns in ["Microsoft.Exchange.Management.ControlPanel.WebControls.", "Microsoft.Exchange.Management.ControlPanel."] {
        t = t.replace(ns, "");
    }
    t.trim().trim_end_matches(';').trim().to_owned()
}

fn quoted(s: &str) -> Option<&str> {
    s.strip_prefix('"').and_then(|r| r.strip_suffix('"')).filter(|r| !r.contains('"'))
}

/// `ThemeResource.GetThemeResource(this, "x")` -> `x`.
fn theme_arg(s: &str) -> Option<&str> {
    s.strip_prefix("ThemeResource.GetThemeResource(this, ").and_then(|r| r.strip_suffix(')')).and_then(quoted)
}

pub fn eval(cx: &mut Ctx, kind: CodeKind, body: &str) -> Res<()> {
    let n = normalize(body);
    // the `if` blocks of `AddEmaiLAddress.aspx` (below), their `}` and `}else{`
    if kind == CodeKind::Stmt && let Some(r) = cond_block(cx, &n) {
        return r;
    }
    if cx.code_skip.last() == Some(&true) {
        return Ok(());
    }
    match kind {
        CodeKind::Bind => unsupported(format!("data binding outside an attribute: {n}")),
        CodeKind::Expr => {
            let n = n.trim_start_matches('=').trim().to_owned();
            let v = expr(cx, &n)?;
            cx.w.write(&v);
            Ok(())
        }
        CodeKind::Stmt => stmt(cx, &n),
    }
}

/// `AddEmaiLAddress.aspx`: `isEUMEditable` is `Page.Request.QueryString["EUMEditable"]` parsed with `bool.Parse` (false when absent); the opening
/// block declares it and the attribute text `visibleAttrib`, then `if(isEUMEditable) {` (the same in a later block) opens a branch, `}` closes it and
/// `}else{` flips it. Anything else is not a conditional block (`None`).
fn cond_block(cx: &mut Ctx, n: &str) -> Option<Res<()>> {
    const DECL: &str = "string eUMEditable = Page.Request.QueryString[\"EUMEditable\"]; bool isEUMEditable = eUMEditable == null? false : bool.Parse(eUMEditable); string visibleAttrib = isEUMEditable ? \"data-visible='{checked, ElementId=rblExternalEmailAddressTypeEUM, ConvertTo=ValueConverter.Not, Mode=OneWay}'\": \"\"; if(isEUMEditable) {";
    let opens = |cx: &mut Ctx| {
        let on = cx.code_eum == Some(true);
        let skipped = cx.code_skip.last() == Some(&true) || !on;
        cx.code_skip.push(skipped);
    };
    if n == DECL {
        let v = match cx.env.query_value("EUMEditable") {
            None => false,
            Some(v) if v.eq_ignore_ascii_case("true") => true,
            Some(v) if v.eq_ignore_ascii_case("false") => false,
            Some(_) => return Some(unsupported("bool.Parse of EUMEditable")),
        };
        cx.code_eum = Some(v);
        opens(cx);
        return Some(Ok(()));
    }
    match n {
        "if(isEUMEditable) {" if cx.code_eum.is_some() => {
            opens(cx);
            Some(Ok(()))
        }
        "}" if !cx.code_skip.is_empty() => {
            cx.code_skip.pop();
            Some(Ok(()))
        }
        "}else{" | "} else {" if !cx.code_skip.is_empty() => {
            let outer = cx.code_skip.len() >= 2 && cx.code_skip[cx.code_skip.len() - 2];
            if let Some(last) = cx.code_skip.last_mut() {
                *last = outer || !*last;
            }
            Some(Ok(()))
        }
        _ => None,
    }
}

fn expr(cx: &mut Ctx, n: &str) -> Res<String> {
    if n == "visibleAttrib" && cx.code_eum.is_some() {
        return Ok(if cx.code_eum == Some(true) { "data-visible='{checked, ElementId=rblExternalEmailAddressTypeEUM, ConvertTo=ValueConverter.Not, Mode=OneWay}'".to_owned() } else { String::new() });
    }
    if let Some(k) = n.strip_prefix("Strings.") {
        return cx.env.string("Strings", k);
    }
    if let Some(f) = theme_arg(n) {
        return Ok(cx.theme(f));
    }
    match n {
        "RtlUtil.IsRtl ? \"rtl\" : \"ltr\"" => Ok(if cx.env.is_rtl() { "rtl" } else { "ltr" }.to_owned()),
        "EcpProfile.CurrentLanguage" => Ok(cx.env.culture.to_owned()),
        "HasHybridParameter ? String.Empty : \"display:none\"" => Ok(if cx.page.has_hybrid { String::new() } else { "display:none".to_owned() }),
        "this.Role" => Ok(cx.page.master_role.clone()),
        "Util.GetSpriteImageSrc(this)" => Ok(cx.theme("clear1x1.gif")),
        other => unsupported(format!("code block expression `{other}`")),
    }
}

fn stmt(cx: &mut Ctx, n: &str) -> Res<()> {
    if n == "Response.Cache.SetCacheability(HttpCacheability.NoCache); Response.Cache.SetNoStore()" {
        cx.no_cache = true;
        return Ok(());
    }
    if let Some(inner) = n.strip_prefix("Response.Write(").and_then(|r| r.strip_suffix(')'))
        && let Some(f) = theme_arg(inner)
    {
        let u = cx.theme(f);
        cx.w.write_direct(&u);
        return Ok(());
    }
    if let Some(lvl) = n.strip_prefix("this.UpdateNavZoneHtml(").and_then(|r| r.strip_suffix(')')) {
        return match lvl {
            "1" => shell::update_nav_zone(cx, 1),
            "2" => shell::update_nav_zone(cx, 2),
            _ => unsupported(format!("UpdateNavZoneHtml({lvl})")),
        };
    }
    if let Some(rest) = n.strip_prefix("if(ActiveSyncSettings.IsABQWarningEnabled) {").or_else(|| n.strip_prefix("if (ActiveSyncSettings.IsABQWarningEnabled) {")) {
        if !super::eac_flights::enabled("ToggleABQWarning") {
            return Ok(());
        }
        let body = rest.trim_end_matches('}').trim();
        if let Some(lit) = body.strip_prefix("Response.Write(\"").and_then(|r| r.strip_suffix("\")")) {
            cx.w.write_direct(&lit.replace("\\\"", "\""));
            return Ok(());
        }
        return unsupported(format!("code block `{n}`"));
    }
    match n {
        "this.RenderCssLinks()" => shell::render_css_links(cx, &["NavCombine.css"]),
        "CssFiles.RenderCssLinks(this, this.cssFiles)" => {
            let files = cx.css_files.clone();
            shell::render_css_links(cx, &files)
        }
        "Util.RenderXDomainChecker(Response)" => {
            cx.drop_xfo = true;
            cx.w.write_direct("<script type=\"text/javascript\"><!-- if (window.self != window.top) { try { var parentLocation = window.parent.location.toString(); } catch(e) { window.location = \"/ecp/error.aspx?cause=DenyCrossDomainHost\"; } } --></script>");
            Ok(())
        }
        "this.RenderAlertBarBegin()" | "this.RenderAlertBarClose()" => {
            // only for `!MailboxFullAccess` / delegated administrators, which an on-premises organization has not (traced: _Default.RenderAlertBarBegin)
            if cx.page.alert_bar { unsupported("alert bar (ESO) is not supported") } else { Ok(()) }
        }
        "this.RenderTopNavBegin()" => shell::render_top_nav_begin(cx),
        "this.RenderTopNavEnd()" => {
            cx.w.write_direct("</div>");
            Ok(())
        }
        "this.RenderTitleBar()" => shell::render_title_bar(cx),
        "this.RenderMiddleNav()" => shell::render_middle_nav(cx),
        "this.RenderMainNavBegin()" => {
            let class = shell::main_nav_class(cx);
            cx.w.write_direct(&format!("<div id=\"MainNav\" class=\"{class}\">"));
            Ok(())
        }
        "this.RenderMainNavEnd()" => {
            cx.w.write_direct("</div>");
            Ok(())
        }
        "this.RenderFooterBar()" => Ok(()),
        other => unsupported(format!("code block `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_drops_namespaces_and_spacing() {
        assert_eq!(normalize("  Response.Write(Microsoft.Exchange.Management.ControlPanel.WebControls.ThemeResource.GetThemeResource(this, \"a.ico\")); "), "Response.Write(ThemeResource.GetThemeResource(this, \"a.ico\"))");
        assert_eq!(theme_arg("ThemeResource.GetThemeResource(this, \"a.ico\")"), Some("a.ico"));
        assert_eq!(theme_arg("ThemeResource.GetThemeResource(this, \"a\" + b)"), None);
    }
}
