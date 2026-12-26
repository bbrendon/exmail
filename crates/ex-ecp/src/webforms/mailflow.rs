//! Slice 10 (mail flow): the code behind of the mail flow pages, ported from `Microsoft.Exchange.Management.ControlPanel`.

use super::engine::{Ctl, K, Res};
use super::render::Ctx;
/// The slab classes of the mail flow pages.
pub(super) fn slab_class(inherits: &str) -> bool {
    matches!(inherits, "Microsoft.Exchange.Management.ControlPanel.AcceptedDomainsSlab" | "Microsoft.Exchange.Management.ControlPanel.MessageTraceSlab")
}

/// The number of the first `ctlNN` id inside the `Content` of a property page sheet. Measured on the lab pages (the rule that ASP.NET
/// applies is not in the decompiled set: it counts literal runs, which the lab shows for `NewMailboxOnPremises.aspx`, but not for
/// the accepted domain pages, so the start is taken from each capture).
pub(super) fn content_auto_start(path: &str) -> Option<u32> {
    match path.rsplit('/').next().unwrap_or("") {
        "NewAcceptedDomain.aspx" => Some(2),
        "EditAcceptedDomain.aspx" => Some(4),
        // the mailbox's limit dialogs (captures of 2026-12-24)
        "EditMailboxMsgSizeRestriction.aspx" | "EditDeliveryOptions.aspx" => Some(1),
        _ => None,
    }
}

fn find_ext<'a>(c: &'a Ctl, tag: &str, out: &mut Vec<&'a Ctl>) {
    if matches!(&c.k, K::Ext(t) if t == tag) {
        out.push(c);
    }
    for k in &c.kids {
        find_ext(k, tag, out);
    }
}

/// The scripts a page asks for besides `BaseForm`'s: `PropertyPageSheet` (`ClientScriptResource` `WizardProperties.js`) on a page that
/// is not a `BaseForm`, and the `ScriptManagerProxy` references.
pub(super) fn pre_scripts(cx: &mut Ctx, tree: &[Ctl]) -> Res<()> {
    let mut sdo = Vec::new();
    let mut refs = Vec::new();
    for t in tree {
        find_ext(t, "ecp:sdopropertysheet", &mut sdo);
        find_ext(t, "asp:scriptreference", &mut refs);
    }
    let mut empty = Vec::new();
    for t in tree {
        find_ext(t, "slab:table", &mut empty);
    }
    if empty.iter().any(|c| c.attr("NoAccess").is_some()) {
        cx.extra_scripts.push("no-list");
    }
    if !sdo.is_empty() && !cx.extra_scripts.contains(&"wizardproperties.js") {
        cx.extra_scripts.push("wizardproperties.js");
    }
    for r in refs {
        // the resource names of the assembly's `ScriptResource`s
        if r.attr("Name") == Some("Microsoft.Exchange.Management.ControlPanel.Client.OrgSettings.js") && !cx.extra_scripts.contains(&"orgsettings.js") {
            // lab: a reference through the proxy puts the toolkit before jquery, and WizardProperties.js before OrgSettings.js
            // (`PublicFolders.slab`)
            if !cx.extra_scripts.contains(&"wizardproperties.js") {
                cx.extra_scripts.push("wizardproperties.js");
            }
            cx.extra_scripts.push("orgsettings.js");
            cx.extra_scripts.push("toolkit-first");
        }
        // Mailbox.js through the proxy: its view models build on the wizard forms' (lab `EditMailboxMsgSizeRestriction.aspx`,
        // `EnableArchiveMailbox.aspx`, `EditArchiveMailbox.aspx`:
        // the toolkit first, then WizardProperties.js, Wizard.js, Mailbox.js)
        if r.attr("Name") == Some("Microsoft.Exchange.Management.ControlPanel.Client.Mailbox.js") && !cx.extra_scripts.contains(&"mailbox.js") {
            for s in ["wizardproperties.js", "wizard.js", "mailbox.js", "toolkit-first"] {
                if !cx.extra_scripts.contains(&s) {
                    cx.extra_scripts.push(s);
                }
            }
        }
        // Rules.js through the proxy (`JournalRules.ascx`): same placement of the toolkit (lab `JournalRules.slab`)
        if r.attr("Name") == Some("Microsoft.Exchange.Management.ControlPanel.Client.Rules.js") && !cx.extra_scripts.contains(&"rules.js") {
            // `Rules.js` requires `WizardProperties.js` (lab `TransportRules.slab`: both are loaded, in that order)
            if !cx.extra_scripts.contains(&"wizardproperties.js") {
                cx.extra_scripts.push("wizardproperties.js");
            }
            cx.extra_scripts.push("rules.js");
            cx.extra_scripts.push("toolkit-first");
        }
    }
    Ok(())
}

/// A slab page whose only slab the user has no role for: the page frame with the caption panel (help link only) and an empty slab table.
pub(super) fn empty_slab(cx: &mut Ctx, table_id: &str, help_id: &str) -> Res<()> {
    cx.w.add_attr("id", table_id);
    cx.w.add_attr("class", "baseFrm");
    cx.w.render_begin_tag("div");
    let cp = format!("{table_id}_CaptionPanel");
    cx.w.add_attr("id", &cp);
    cx.w.add_attr("class", "capPane");
    cx.w.add_attr("dock", "top");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_attr("cellspacing", "0");
    cx.w.add_attr("class", "tb ");
    cx.w.render_begin_tag("table");
    cx.w.render_begin_tag("tr");
    cx.w.add_attr("class", "captionTd");
    cx.w.render_begin_tag("td");
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.add_attr("class", "helpTd");
    cx.w.render_begin_tag("td");
    cx.w.render_begin_tag("div");
    let help = cx.env.string("Strings", "Help")?;
    cx.w.add_attr("id", &format!("{cp}_HelpLink"));
    cx.w.add_attr("title", &help);
    cx.w.add_attr("class", "helpLink");
    cx.w.add_attr("onclick", "PopupWindowManager.showHelpClient(this.href); return false;");
    cx.w.add_attr_raw("href", &super::slab::url_encode_help(&super::slab::help_href(cx, help_id)));
    cx.w.render_begin_tag("a");
    cx.w.write(&super::engine::encode_text(&help));
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.write_line();
    cx.w.render_end_tag();
    cx.w.add_attr("class", "slbTblCtnPnl topSpc");
    cx.w.add_attr("dock", "fill");
    cx.w.render_begin_tag("div");
    cx.w.add_attr("class", "slbTbl");
    cx.w.add_attr("cellspacing", "0");
    cx.w.collapse();
    cx.w.add_attr("cellpadding", "0");
    cx.w.add_attr("role", "presentation");
    cx.w.render_begin_tag("table");
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    cx.w.render_end_tag();
    let mut d = super::ecp::Desc::default();
    d.bool("DockEnabled", true);
    super::ecp::create(cx, "SlabTable", &d, Some(table_id));
    Ok(())
}
