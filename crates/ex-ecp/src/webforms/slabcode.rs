//! The code behind of the recipient slabs (`RecipientSlabControl`, `DistributionGroupsSlabControl`), applied to the control tree before
//! it renders.

use super::engine::{Ctl, Env, K, Res, unsupported};

/// Marks the list view of a `RecipientSlabControl`.
pub(super) const RECIPIENT_SLAB: &str = "x-recipient-slab";
/// The attribute the slab's `RecipientFilterEditorFeatureSet` is copied to on its list view (`RecipientSlabControl.OnPreRender` reads it).
pub const FEATURE_SET: &str = "x-featureset";

fn is_list_view(c: &Ctl) -> bool {
    matches!(&c.k, K::Ext(t) if t == "ecp:listview" || t == "ecp:publicfolderslistview" || t == "ecp:office365groupmembershiplistview")
}

fn find_list_view(kids: &mut [Ctl]) -> Option<&mut Ctl> {
    for k in kids {
        if is_list_view(k) {
            return Some(k);
        }
        if let Some(f) = find_list_view(&mut k.kids) {
            return Some(f);
        }
    }
    None
}

fn command(tag: &str, attrs: &[(&str, &str)]) -> Ctl {
    Ctl { k: K::Ext(tag.to_owned()), id: None, cid: String::new(), attrs: attrs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(), kids: Vec::new(), visible: true }
}

fn is_command(c: &Ctl) -> bool {
    matches!(&c.k, K::Ext(t) if super::cmds::COMMAND_TAGS.contains(&t.as_str()))
}

fn attr_set(c: &mut Ctl, name: &str, value: &str) {
    match c.attrs.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
        Some(a) => a.1 = value.to_owned(),
        None => c.attrs.push((name.to_owned(), value.to_owned())),
    }
}

/// `RecipientSlabControl` (feature set for the advanced search values) and the slab classes with an `OnLoad`.
pub fn on_load(env: &Env, class: &str, sattrs: &[(String, String)], kids: &mut Vec<Ctl>) -> Res<()> {
    super::servers::vdir_on_load(env, kids)?;
    if super::delivery_pages::slab_class(class) {
        return super::delivery_pages::slab_on_load(sattrs, kids);
    }
    if class == "Microsoft.Exchange.Management.ControlPanel.ReceiveConnectors" {
        return super::connectors::receive_connectors_on_load(env, kids);
    }
    if class == "Microsoft.Exchange.Management.ControlPanel.DisconnectedMailbox" {
        return super::connectors::disconnected_mailbox_on_load(env, kids);
    }
    let Some(lv) = find_list_view(kids) else { return Ok(()) };
    if let Some((_, v)) = sattrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("RecipientFilterEditorFeatureSet")) {
        lv.attrs.push((FEATURE_SET.to_owned(), v.clone()));
    }
    // `RecipientSlabControl.OnPreRender` gives its list view's search box the values whatever the list view declares (`Databases.ascx`)
    if class == "Microsoft.Exchange.Management.ControlPanel.WebControls.RecipientSlabControl" {
        lv.attrs.push((RECIPIENT_SLAB.to_owned(), String::new()));
    }
    if class.ends_with(".DistributionGroupsSlabControl") {
        distribution_groups(env, lv)?;
    }
    Ok(())
}

/// `DistributionGroupsSlabControl.OnLoad`.
fn distribution_groups(env: &Env, lv: &mut Ctl) -> Res<()> {
    // `Office365GroupHelper.IsUserValidToCreateOffice365Groups`: the `MultiTenant` role first (cloud only); then Azure AD checks exmail lacks
    if super::eac_flights::enabled("ModernGroupManagement") && env.roles.is_in_role("MultiTenant+New-UnifiedGroup@W:Organization+Get-AcceptedDomain@C:OrganizationConfig") {
        return unsupported("Microsoft 365 groups are not supported");
    }
    // AddNewDistributionGroupCommandToDropDown(false): the first item of the split button
    let text = env.string("Strings", "NewDistributionGroupText")?;
    let new_dg = command(
        "ecp:wizardcommand",
        &[
            ("Name", "NewDistributionGroup"),
            ("Roles", "Enterprise+New-DistributionGroup@W:Organization,MultiTenant+New-DistributionGroup@W:Organization+Get-AcceptedDomain@C:OrganizationConfig"),
            ("Text", &text),
            ("NavigateUrl", "NewPlainDistributionGroup.aspx"),
            ("DialogSize", "800,564"),
        ],
    );
    match lv.kids.iter_mut().find(|k| is_command(k) && k.attrs.iter().any(|(a, v)| a.eq_ignore_ascii_case("Name") && v == "NewDistributionGroupSplitButton")) {
        Some(dd) => dd.kids.insert(0, new_dg),
        None => return unsupported("DistributionGroupsSlabControl without NewDistributionGroupSplitButton"),
    }
    // RestoreGroupSettings: `IsUnifiedGroupRestorationEnabled` needs `IsUserValidToSeeOffice365Groups` (cloud): off
    let mut n = 0;
    for k in lv.kids.iter_mut() {
        if matches!(&k.k, K::Ext(t) if t == "ecp:columnheader") {
            if n == 2 {
                attr_set(k, "DefaultOff", "true");
                attr_set(k, "EnableExport", "false");
            }
            if n == 3 {
                attr_set(k, "Width", "50%");
            }
            n += 1;
        }
    }
    for (n, k) in lv.kids.iter_mut().filter(|k| is_command(k)).enumerate() {
        if n == 8 {
            attr_set(k, "ConfirmDialogType", "Information");
        }
    }
    Ok(())
}
