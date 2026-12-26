//! Small controls of the control panel that pages of the navigation use (slice `ecpwalkC`): the sprites, `StringValuePair`,
//! `WaterMarkedTextBox`, `DetailsTable` and `EcpHyperLink`. Ported from `Microsoft.Exchange.Management.ControlPanel.WebControls`
//! (`CommonSprite`, `CommandSprite`, `WaterMarkedTextBox`, `DetailsTable`, `EcpHyperLink`) and `Microsoft.Exchange.Management.ControlPanel`
//! (`StringValuePair`); the markup is taken from lab captures of the pages (`analysis/raw/ecp-captures/w-*`, `o2-*`).

use super::ecp::{Desc, create};
use super::engine::{Ctl, K, Res, encode_text, unsupported};
use super::render::{Ctx, render as render_ctl};

const TAGS: [&str; 6] = ["ecp:commonsprite", "ecp:commandsprite", "ecp:stringvaluepair", "ecp:watermarkedtextbox", "ecp:detailstable", "ecp:ecphyperlink"];

pub fn known(tag: &str) -> bool {
    TAGS.contains(&tag)
}

/// The value holders of `AdhocValues` take no automatic id (like `ecp:valuepair`); the other controls do.
pub fn no_auto_id(tag: &str) -> bool {
    !known(tag) || tag == "ecp:stringvaluepair"
}

/// `CommonSprite.SpriteId` names and `CommonSprite.ImageStyles` (same order).
const COMMON: [(&str, &str); 32] = [
    ("NONE", ""),
    ("OutlookLogo", "OutlookLogo"),
    ("fvaArrow", "fvaArrow"),
    ("Warning32", "Warning32"),
    ("Aok", "A-CO"),
    ("OfficeLogo", "OfficeLogo"),
    ("SignInArrow", "B-CO"),
    ("Expand", "Expand"),
    ("Collapse", "Collapse"),
    ("TrendingNeutral", "TrendingNeutral"),
    ("Information", "Information"),
    ("Information16", "Information16"),
    ("Warning", "Warning"),
    ("Warning16", "Warning16"),
    ("Error", "Error"),
    ("Blank", "Blank"),
    ("ArrowExpand", "ArrowExpand"),
    ("Error16", "Error16"),
    ("ArrowDownW", "ArrowDownW"),
    ("TrendingDown", "TrendingDown"),
    ("TrendingUp", "TrendingUp"),
    ("ArrowDown", "ArrowDown"),
    ("shadowBottom", "FvaBottom"),
    ("Plus", "Plus"),
    ("Minus", "Minus"),
    ("shadowTop", "FvaTop"),
    ("ItemChecked", "ItmChk"),
    ("ItemDisabledChecked", "cbItmDisabled > .cbChkCol > .ItmChk"),
    ("Previous", "Previous"),
    ("Next", "Next"),
    ("MetroDelete_small", "formletClose"),
    ("MoreInfo", "C-CO"),
];

/// `CommonSprite.GetCssClass`: `CommonSprite <style>`, empty for `NONE`; `None` for a name the enum does not have.
pub fn common_css_class(id: &str) -> Option<String> {
    let (n, style) = COMMON.iter().find(|(n, _)| n.eq_ignore_ascii_case(id))?;
    Some(if *n == "NONE" { String::new() } else { format!("CommonSprite {style}") })
}

pub fn render(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    match tag {
        "ecp:commonsprite" | "ecp:commandsprite" => sprite(cx, c, tag == "ecp:commandsprite"),
        "ecp:watermarkedtextbox" => water_marked_text_box(cx, c),
        "ecp:detailstable" => details_table(cx, c),
        "ecp:ecphyperlink" => ecp_hyperlink(cx, c),
        // `StringValuePair` holds a value for `AdhocValues`; it draws nothing
        _ => Ok(()),
    }
}

/// `CommonSprite`/`CommandSprite : BaseSprite : Image`, `OnPreRender`: `CssClass` + " " + the sprite class, `ImageUrl` the clear gif
/// (`BaseSprite.GetSpriteImageSrc`), a `title` attribute of the alternate text, `GenerateEmptyAlternateText`.
fn sprite(cx: &mut Ctx, c: &Ctl, command: bool) -> Res<()> {
    let id = c.attr("ImageId").unwrap_or("NONE");
    let sprite_class = if command {
        if id.eq_ignore_ascii_case("NONE") { Some(String::new()) } else { super::sprites::css_class(id) }
    } else {
        common_css_class(id)
    };
    let Some(sprite_class) = sprite_class else { return unsupported(format!("sprite image {id}")) };
    if c.id.is_some() {
        cx.w.add_attr("id", &c.cid);
    }
    cx.w.add_attr("class", &format!("{} {sprite_class}", c.attr("CssClass").unwrap_or("")));
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "imageid", "alternatetext", "cssclass", "runat"]);
    let alt = c.attr("AlternateText").unwrap_or("");
    cx.w.add_attr("title", alt);
    let clear = cx.theme("clear1x1.gif");
    cx.w.add_attr_raw("src", &clear);
    cx.w.add_attr("alt", alt);
    cx.w.render_begin_tag("img");
    cx.w.render_end_tag();
    Ok(())
}

/// `WaterMarkedTextBox : TextBox` with a `TextBoxWatermarkExtender` child (id `watermarkBehavior` + a new GUID, no markup): the text box
/// as `asp:TextBox`, then the script control `WaterMarkedTextBox` (`WatermarkBehavior` component) and the extender's behavior.
fn water_marked_text_box(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let mut t = c.clone();
    t.k = K::TextBox;
    t.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("watermarktext") && !k.eq_ignore_ascii_case("watermarkcssclass"));
    render_ctl(cx, &t)?;
    let scope = c.cid.strip_suffix(c.id.as_deref().unwrap_or("\u{0}")).unwrap_or("");
    let guid = {
        let b = (cx.env.random)(16);
        let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
        let h = format!("{h:0<32}");
        format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
    };
    let wid = format!("{scope}watermarkBehavior{guid}");
    let mut d = Desc::default();
    d.component("WatermarkBehavior", &wid);
    create(cx, "WaterMarkedTextBox", &d, Some(&c.cid));
    let mut d = Desc::default();
    d.str("WatermarkCssClass", c.attr("WaterMarkCssClass").unwrap_or(""));
    d.str("WatermarkText", c.attr("WatermarkText").unwrap_or(""));
    d.str("id", &wid);
    create(cx, "AjaxControlToolkit.TextBoxWatermarkBehavior", &d, Some(&c.cid));
    cx.watermark_submit(true, &wid, &wid);
    Ok(())
}

/// `EcpHyperLink : HyperLink`: `NavigateUrl` is the help link of `HelpId` (`HelpLink.GetHrefNoEncoding`), `onclick` opens it in the help window.
fn ecp_hyperlink(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    if c.id.is_some() {
        cx.w.add_attr("id", &c.cid);
    }
    if let Some(cl) = c.attr("CssClass") {
        cx.w.add_attr("class", cl);
    }
    super::engine::add_markup_attrs(&mut cx.w, c, &["id", "helpid", "runat"]);
    cx.w.add_attr("onclick", "PopupWindowManager.showHelpClient(this.href); return false;");
    let href = super::slab::help_href(cx, c.attr("HelpId").unwrap_or("Default"));
    cx.w.add_attr("href", &href);
    cx.w.render_begin_tag("a");
    // Lab (`HomePage.aspx`): a link whose content is a `Literal` control is written without the white space around it
    let literal = c.kids.iter().any(|k| k.k == K::Literal);
    for k in &c.kids {
        if literal && matches!(&k.k, K::Text(t) if t.trim().is_empty()) {
            continue;
        }
        render_ctl(cx, k)?;
    }
    cx.w.render_end_tag();
    Ok(())
}

/// One parsed element of the markup of a `DetailsTable`: the literal `<tr>`/`<td>` tags of its content become the rows and cells
/// (`HtmlTableRowControlBuilder`, `HtmlTableCellControlBuilder`); text outside a cell is dropped, text in a cell is kept.
enum Part<'a> {
    Row(String),
    EndRow,
    Cell(String),
    EndCell,
    Text(String),
    Ctl(&'a Ctl),
}

fn tag_attrs(open: &str) -> Vec<(String, String)> {
    // `class="x" width='3'` of the begin tag text (without `<td` and `>`)
    let mut out = Vec::new();
    let b = open.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let s = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        let name = &open[s..i];
        if name.is_empty() {
            break;
        }
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let vs = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                val = open[vs..i].to_owned();
                i += 1;
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                val = open[vs..i].to_owned();
            }
        }
        out.push((name.to_owned(), val));
    }
    out
}

fn parts(kids: &[Ctl]) -> Vec<Part<'_>> {
    let mut out = Vec::new();
    for k in kids {
        let K::Text(t) = &k.k else {
            out.push(Part::Ctl(k));
            continue;
        };
        let mut rest = t.as_str();
        while !rest.is_empty() {
            let Some(lt) = rest.find('<') else {
                out.push(Part::Text(rest.to_owned()));
                break;
            };
            let after = &rest[lt + 1..];
            let skip = usize::from(after.starts_with('/'));
            let name_end = after[skip..].find(|ch: char| ch.is_ascii_whitespace() || ch == '>' || ch == '/').map_or(after.len(), |i| i + skip);
            let name = after[..name_end].to_ascii_lowercase();
            let Some(gt) = after.find('>') else {
                out.push(Part::Text(rest.to_owned()));
                break;
            };
            let is_ours = matches!(name.as_str(), "tr" | "td" | "/tr" | "/td");
            if !is_ours {
                out.push(Part::Text(rest[..lt + 1 + gt + 1].to_owned()));
                rest = &rest[lt + 1 + gt + 1..];
                continue;
            }
            if lt > 0 {
                out.push(Part::Text(rest[..lt].to_owned()));
            }
            let attrs = after[name_end..gt].to_owned();
            out.push(match name.as_str() {
                "tr" => Part::Row(attrs),
                "td" => Part::Cell(attrs),
                "/tr" => Part::EndRow,
                _ => Part::EndCell,
            });
            rest = &rest[lt + 1 + gt + 1..];
        }
    }
    out
}

fn open_tag(cx: &mut Ctx, tag: &str, attrs: &str) {
    for (k, v) in tag_attrs(attrs) {
        cx.w.add_attr(&k, &v);
    }
    cx.w.html_control_begin(tag, true);
}

/// `DetailsTable : HtmlTable` (plain `table` for a browser the control does not script; the lab capture is taken without a user agent):
/// `HtmlTable.RenderChildren`/`HtmlTableRow`/`HtmlTableCell` write a line break after each begin tag of a table and row, and after each
/// end tag of a cell, row and table, with one more tab for what is inside.
fn details_table(cx: &mut Ctx, c: &Ctl) -> Res<()> {
    let script = cx.browser.safari || cx.browser.firefox || cx.browser.chrome;
    if script && c.id.is_none() {
        cx.w.add_attr("id", &c.cid);
        create(cx, "DetailsTable", &Desc::default(), Some(&c.cid));
    }
    for (k, v) in &c.attrs {
        if !k.contains('\u{0}') && !k.eq_ignore_ascii_case("runat") {
            cx.w.add_attr(k, v);
        }
    }
    if c.id.is_some() {
        // an id comes first (`HtmlControl.RenderAttributes`)
        return unsupported("DetailsTable with an id");
    }
    cx.w.html_control_begin("table", true);
    cx.w.write_line();
    cx.w.indent(1);
    let mut in_row = false;
    let mut in_cell = false;
    for p in parts(&c.kids) {
        match p {
            Part::Row(a) if !in_row && !in_cell => {
                open_tag(cx, "tr", &a);
                cx.w.write_line();
                cx.w.indent(1);
                in_row = true;
            }
            Part::EndRow if in_row && !in_cell => {
                cx.w.indent(-1);
                cx.w.write("</tr>");
                cx.w.write_line();
                in_row = false;
            }
            Part::Cell(a) if in_row && !in_cell => {
                open_tag(cx, "td", &a);
                in_cell = true;
            }
            Part::EndCell if in_cell => {
                cx.w.write("</td>");
                cx.w.write_line();
                in_cell = false;
            }
            Part::Text(t) if in_cell => cx.w.write(&t),
            Part::Ctl(k) if in_cell => render_ctl(cx, k)?,
            Part::Text(t) if t.trim().is_empty() => {}
            Part::Ctl(_) | Part::Text(_) => return unsupported("DetailsTable content outside a cell"),
            _ => return unsupported("DetailsTable with a misplaced row or cell"),
        }
    }
    if in_row || in_cell {
        return unsupported("DetailsTable with an open row or cell");
    }
    cx.w.indent(-1);
    cx.w.write("</table>");
    cx.w.write_line();
    let _ = encode_text;
    Ok(())
}
