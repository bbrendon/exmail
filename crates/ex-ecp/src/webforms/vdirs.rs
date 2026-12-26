//! Code behind of the virtual directory pages (`VDirMgmt/`).

use super::engine::{Ctl, Env, Res, unsupported};

pub(super) const VIEW_PAGE: &str = "Microsoft.Exchange.Management.ControlPanel.ViewVirtualDirectory";

/// The schemas `ViewVirtualDirectory.OnInit` accepts (exact, case sensitive).
const SCHEMAS: [&str; 8] = [
    "OWAVirtualDirectory",
    "ECPVirtualDirectory",
    "AutoDiscVirtualDirectory",
    "EASVirtualDirectory",
    "EWSVirtualDirectory",
    "OABVirtualDirectory",
    "PowershellVirtualDirectory",
    "MapiVirtualDirectory",
];

/// The sheet's service is the DDI schema of the query string; another value is a
/// `BadQueryParameterException`.
pub(super) fn view_on_init(env: &Env<'_>, tree: &mut [Ctl]) -> Res<()> {
    let Some(schema) = env.query_value("schema").filter(|s| SCHEMAS.contains(&s.as_str())) else {
        return unsupported(super::BAD_QUERY);
    };
    let url = format!("/ecp/DDI/DDIService.svc?schema={schema}&workflow=GetForSDO");
    set_service_url(tree, "vdirSDO", &url);
    Ok(())
}

fn set_service_url(tree: &mut [Ctl], id: &str, url: &str) {
    for c in tree {
        if c.id.as_deref() == Some(id) {
            c.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("ServiceUrl"));
            c.attrs.push(("ServiceUrl".to_owned(), url.to_owned()));
        }
        set_service_url(&mut c.kids, id, url);
    }
}
