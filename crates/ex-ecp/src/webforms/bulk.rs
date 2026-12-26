//! The confirmation dialog of the bulk "Enable"/"Disable" links (`BulkEdit/CommonSwitchPage.aspx?functionaltype=...`): the page's
//! `<%$ DynamicValue:BulkEditUtility.* %>` expressions.

use super::engine::{Env, Res, unsupported};

/// Any other value is `BulkEditUtility.GetBulkEditPageId`'s fault or a page exmail does not have.
const PAGES: &[(&str, &str, &str)] = &[
    // (functionaltype, the resource names' infix, the workflow's infix)
    ("EnableOWA", "EnableOWA", "EnableOWA"),
    ("DisableOWA", "DisableOWA", "DisableOWA"),
    ("EnableEAS", "EnableEAS", "EnableEAS"),
    ("DisableEAS", "DisableEAS", "DisableEAS"),
    ("EnablePOP3", "EnablePOP3", "EnablePOP3"),
    ("DisablePOP3", "DisablePOP3", "DisablePOP3"),
    ("EnableIMAP", "EnableIMAP", "EnableIMAP"),
    ("DisableIMAP", "DisableIMAP", "DisableIMAP"),
    ("EnableMAPI", "EnableMAPI", "EnableMAPI"),
    ("DisableMAPI", "DisableMAPI", "DisableMAPI"),
];

pub fn dynamic_value(env: &Env<'_>, name: &str) -> Res<String> {
    let kind = env.query_value("functionaltype").unwrap_or_default();
    let Some((_, infix, workflow)) = PAGES.iter().find(|(k, _, _)| *k == kind) else { return unsupported(format!("bulk edit page {kind}")) };
    match name {
        "BulkEditUtility.ConfirmationText" => env.string("Strings", &format!("{infix}Confirmation")),
        "BulkEditUtility.PageTitle" => env.string("Strings", &format!("BulkEdit{infix}Title")),
        "BulkEditUtility.PageCaption" => env.string("Strings", &format!("BulkEdit{infix}Caption")),
        "BulkEditUtility.ServiceUrl" => Ok(format!("../DDI/DDIService.svc?schema=BulkEditMailbox&Workflow=Bulk{workflow}WorkFlow")),
        other => unsupported(format!("DynamicValue {other}")),
    }
}
