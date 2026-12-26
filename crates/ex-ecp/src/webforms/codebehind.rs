//! Code behind of `BaseForm` pages that fill or hide controls of the markup before the page renders.
//!

use super::engine::{Ctl, Env, K, Res, unsupported};

/// `DomainContentConfig.CharacterSetList` (name, description).
const CHARSETS: &[(&str, &str)] = &[
    ("", "None"),
    ("big5", "Chinese Traditional (Big5)"),
    ("din_66003", "German (IA5)"),
    ("euc-jp", "Japanese (EUC)"),
    ("euc-kr", "Korean (EUC)"),
    ("gb18030", "Chinese Simplified (GB18030)"),
    ("gb2312", "Chinese Simplified (GB2312)"),
    ("hz-gb-2312", "Chinese Simplified (HZ)"),
    ("iso-2022-jp", "Japanese (JIS)"),
    ("iso-2022-kr", "Korean (ISO)"),
    ("iso-8859-1", "Western European (ISO)"),
    ("iso-8859-13", "Estonian (ISO)"),
    ("iso-8859-15", "Latin 9 (ISO)"),
    ("iso-8859-2", "Central European (ISO)"),
    ("iso-8859-3", "Latin 3 (ISO)"),
    ("iso-8859-4", "Baltic (ISO)"),
    ("iso-8859-5", "Cyrillic (ISO)"),
    ("iso-8859-6", "Arabic (ISO)"),
    ("iso-8859-7", "Greek (ISO)"),
    ("iso-8859-8", "Hebrew (ISO)"),
    ("iso-8859-9", "Turkish (ISO)"),
    ("koi8-r", "Cyrillic (KOI8-R)"),
    ("koi8-u", "Cyrillic (KOI8-U)"),
    ("ks_c_5601-1987", "Korean (Windows)"),
    ("ns_4551-1", "Norwegian (IA5)"),
    ("sen_850200_b", "Swedish (IA5)"),
    ("shift_jis", "Japanese (Shift-JIS)"),
    ("utf-7", "Unicode (UTF-7)"),
    ("utf-8", "Unicode (UTF-8)"),
    ("windows-1250", "Central European (Windows)"),
    ("windows-1251", "Cyrillic (Windows)"),
    ("windows-1252", "Western European (Windows)"),
    ("windows-1253", "Greek (Windows)"),
    ("windows-1254", "Turkish (Windows)"),
    ("windows-1255", "Hebrew (Windows)"),
    ("windows-1256", "Arabic (Windows)"),
    ("windows-1257", "Baltic (Windows)"),
    ("windows-1258", "Vietnamese (Windows)"),
    ("windows-874", "Thai (Windows)"),
];

fn item(text: String, value: &str, selected: bool) -> Ctl {
    let mut attrs = vec![("Text".to_owned(), text), ("Value".to_owned(), value.to_owned())];
    if selected {
        attrs.push(("Selected".to_owned(), "true".to_owned()));
    }
    Ctl { k: K::Ext("asp:listitem".to_owned()), id: None, cid: String::new(), attrs, kids: Vec::new(), visible: true }
}

fn find<'a>(tree: &'a mut [Ctl], id: &str) -> Res<&'a mut Ctl> {
    match tree.iter_mut().find_map(|c| c.find_mut(id)) {
        Some(c) => Ok(c),
        None => unsupported(format!("control {id} of the code behind")),
    }
}

fn set_attr(attrs: &mut Vec<(String, String)>, name: &str, value: String) {
    attrs.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    attrs.push((name.to_owned(), value));
}

/// `ExtenderControlBase.AddElementProperty` / `ControlAssociationExtender.GetScriptDescriptors`: the extender names a plain element
/// by its markup id and says when its target is a `RadioButtonList`.
fn mark_extenders(tree: &mut [Ctl]) {
    fn walk(c: &Ctl, ids: &mut Vec<String>, radios: &mut Vec<String>) {
        if let Some(id) = &c.id {
            ids.push(id.to_ascii_lowercase());
            if matches!(&c.k, K::Ext(t) if t == "asp:radiobuttonlist") {
                radios.push(id.to_ascii_lowercase());
            }
        }
        for k in &c.kids {
            walk(k, ids, radios);
        }
    }
    let (mut ids, mut radios) = (Vec::new(), Vec::new());
    for c in tree.iter() {
        walk(c, &mut ids, &mut radios);
    }
    for c in tree {
        super::options::mark_associations(c, &ids, &radios);
    }
}

/// `RetentionUtils.PopulateRetentionTypes`: the `ElcFolderType` values a new default tag can have, `Inbox` selected.
fn populate_types(env: &Env, tree: &mut [Ctl]) -> Res<()> {
    const TYPES: [&str; 14] = [
        "Calendar", "DeletedItems", "Drafts", "Inbox", "JunkEmail", "Journal", "Notes", "Outbox", "SentItems", "RssSubscriptions", "SyncIssues",
        "ConversationHistory", "Clutter", "Archive",
    ];
    let mut items = Vec::new();
    for t in TYPES {
        // the control panel's `EnumStrings` holds these under the `DirectoryStrings` names (the lab: `Junk Email`, `Sync issues`)
        let Some(key) = crate::ddi::workflow::retention::elc_key(t) else { return unsupported(format!("folder type {t}")) };
        let text = env.string("EnumStrings", key)?;
        items.push(item(text, t, t == "Inbox"));
    }
    find(tree, "ddlType")?.kids.extend(items);
    Ok(())
}

/// `RetentionUtils.PopulateRetentionActions`: the actions, the first one selected; moving to the archive only when `include_archive`.
fn populate_actions(env: &Env, tree: &mut [Ctl], include_archive: bool) -> Res<()> {
    let mut items = Vec::new();
    for (value, key) in [("DeleteAndAllowRecovery", "RetentionActionEnumDeleteAndAllowRecovery"), ("PermanentlyDelete", "RetentionActionEnumPermanentlyDelete"), ("MoveToArchive", "RetentionActionEnumMoveToArchive")] {
        if value == "MoveToArchive" && !include_archive {
            continue;
        }
        let first = items.is_empty();
        items.push(item(env.string("Strings", key)?, value, first));
    }
    find(tree, "rblRetentionAction")?.kids.extend(items);
    Ok(())
}

/// Set on an editor that uses the recipient picker of Outlook on the web: its `PickerCallerType`.
pub(super) const OWA_PICKER_CALLER: &str = "data-ex-owapicker";

/// Set on an editor declared in a master page of another directory: the `href` of its `#` links.
pub(super) const MASTER_HASH: &str = "data-ex-masterhash";

/// `ConnectMailboxWizard.aspx` differs from Exchange where this server has no user object apart from the mailbox
/// (analysis/117): no linked mailbox, and the account to connect to is typed as an e-mail address (which `Connect-Mailbox
/// -User` takes) instead of picked from the mail-disabled users, of which there are none but the mailbox's own.
fn connect_mailbox_wizard(tree: &mut [Ctl]) -> Res<()> {
    let types = &mut find(tree, "selectmailboxtype")?.kids;
    types.retain(|k| !k.attr("Value").is_some_and(|v| v == "LinkedMailbox"));
    let picker = find(tree, "pickerUser")?;
    picker.k = K::TextBox;
    picker.kids.clear();
    // a text box binds `text` where the picker bound `value`
    let binding = picker.attr("data-value").unwrap_or_default().replace("AllowDisabledValue=false", "AlwaysDirty=true");
    picker.attrs.retain(|(k, _)| k.eq_ignore_ascii_case("id") || k.eq_ignore_ascii_case("runat"));
    set_attr(&mut picker.attrs, "data-text", binding);
    set_attr(&mut picker.attrs, "MaxLength", "320".to_owned());
    // as the picker it replaces: the script makes a control, which holds the binding, only of an element that names one
    set_attr(&mut picker.attrs, "data-control", "TextBox".to_owned());
    Ok(())
}

/// The code behind of the page class `inherits`: controls of the page `tree`, attributes of the base form and the page title.
pub fn on_load(env: &Env, inherits: &str, tree: &mut [Ctl], attrs: &mut Vec<(String, String)>, title: &mut String) -> Res<()> {
    if env.path.to_ascii_lowercase().ends_with("/usersgroups/connectmailboxwizard.aspx") {
        connect_mailbox_wizard(tree)?;
    } else if inherits == "Microsoft.Exchange.Management.ControlPanel.NewRemoteDomain" {
        for id in ["ddNonMIMECharacterSet", "ddMIMECharacterSet"] {
            find(tree, id)?.kids.extend(CHARSETS.iter().map(|(name, text)| item((*text).to_owned(), name, false)));
        }
    } else if inherits == "Microsoft.Exchange.Management.ControlPanel.NewDistributionGroup" {
        // the recipient pickers of Outlook on the web (`PickerCallerType.GroupsOwners`, `GroupsMembers`) for who may use them
        // (`OwaPickerUtil.CanUseOwaPicker`)
        if env.roles.is_in_role("LogonUserMailbox+OWA+MailboxFullAccess+!DelegatedAdmin") {
            for (id, caller) in [("ceManagedBy", "4"), ("ceMembers", "5")] {
                let editor = &mut find(tree, id)?.attrs;
                set_attr(editor, OWA_PICKER_CALLER, caller.to_owned());
            }
        }
        // the editors are declared in `~/UsersGroups/NewMailGroupMaster.Master`, the page is in `MyGroups`
        for id in ["ceManagedBy", "ceMembers"] {
            set_attr(&mut find(tree, id)?.attrs, MASTER_HASH, "../UsersGroups/#".to_owned());
        }
        set_attr(&mut find(tree, "Wizard1")?.attrs, "vm-IsInOwaOption", "true".to_owned());
    } else if inherits == "Microsoft.Exchange.Management.ControlPanel.ViewDistributionGroup" {
        // `OnPreRender` of a pane that can be saved (`SkipReadOnlyCheck`): the commit button takes its text and confirmation from the
        // object, the cancel button closes
        let button = format!("{}_ButtonsPanel_btnCommit", super::dialog::PLACEHOLDER);
        let bindings = [("ActionShown", "innerHTML"), ("CommitConfirmMessage", "confirmMessage"), ("CommitConfirmMessageTargetName", "confirmMessageTarget")];
        let bindings: Vec<String> = bindings.iter().map(|(p, c)| format!("{p}={button}|{c}")).collect();
        set_attr(&mut find(tree, "ViewDistributionGroups")?.attrs, "data-ex-bindings", bindings.join(";"));
        set_attr(attrs, "CancelButtonText", env.string("ClientStrings", "Close")?);
    } else if inherits == "Microsoft.Exchange.Management.ControlPanel.PropertiesPickerForm" {
        // `PropertiesPickerForm.OnPreRender`: the class of the pane; `OnLoad` sets the selection mode of the list, which gets no
        // status bar (lab: `ListView` `Features` 368)
        set_attr(&mut find(tree, "PickRPTs")?.attrs, "CssClass", "PickerPane".to_owned());
        set_attr(&mut find(tree, "pickerContent")?.attrs, super::pickers::NO_STATUS, "true".to_owned());
    } else if inherits == "Microsoft.Exchange.Management.ControlPanel.DeviceModelPicker" {
        // The family the rule dialog picked
        if let Some(family) = env.query_value("dt").filter(|v| !v.is_empty()) {
            set_attr(&mut find(tree, "lblDeviceType")?.attrs, "Text", family);
        }
    } else if inherits == "Microsoft.Exchange.Management.ControlPanel.NewRetentionPolicyTag" {
        let group = env.query_value("typeGroup").filter(|g| !g.is_empty());
        let Some(group) = group else { return unsupported("bad query parameter typeGroup") };
        find(tree, "divType")?.visible = false;
        let mut include_archive = true;
        let caption = if group.eq_ignore_ascii_case("SystemFolder") {
            find(tree, "tbxTypeHidden")?.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("Text"));
            find(tree, "divType")?.visible = true;
            find(tree, "tbxTypeHidden")?.visible = false;
            populate_types(env, tree)?;
            include_archive = false;
            "NewRetentionTagForSystemFolder"
        } else {
            let (hidden, caption) = if group.eq_ignore_ascii_case("All") {
                ("All", "NewRetentionTagForAll")
            } else if group.eq_ignore_ascii_case("Personal") {
                ("Personal", "NewRetentionTagForPersonal")
            } else {
                return unsupported("bad query parameter typeGroup");
            };
            set_attr(&mut find(tree, "tbxTypeHidden")?.attrs, "Text", hidden.to_owned());
            caption
        };
        let caption = env.string("Strings", caption)?;
        set_attr(attrs, "Caption", caption.clone());
        *title = caption;
        populate_actions(env, tree, include_archive)?;
        mark_extenders(tree);
    } else if env.path.to_ascii_lowercase().ends_with("/organize/editretentionpolicytag.aspx") {
        // Only when the preloaded `GetObject` answer succeeded
        mark_extenders(tree);
        let Some(id) = env.query_value("id") else { return Ok(()) };
        let answer = (env.preload)("GetObject", "schema=RetentionPolicyTag", "", &id);
        let value: Option<serde_json::Value> = answer.and_then(|a| serde_json::from_str(&a).ok());
        let Some(kind) = value.as_ref().and_then(|v| v["Output"][0]["Type"].as_str()) else { return Ok(()) };
        // `ElcFolderType.All` or `Personal`
        let include_archive = kind == "All" || kind == "Personal";
        if include_archive {
            find(tree, "divType")?.visible = false;
        }
        populate_actions(env, tree, include_archive)?;
    }
    Ok(())
}
