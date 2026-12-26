//! `Web.sitemap` and the URL authorization of `Web.config`, the way ASP.NET's `XmlSiteMapProvider` with security
//! trimming sees them (`EacSiteMapProvider.IsAccessibleToUser` -> `SiteMapProvider.IsAccessibleToUser` -> URL authorization).

use super::markup::{Xml, parse_xml};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// What the page asks of the user's role set (`RbacPrincipal.IsInRole`).
pub trait Roles {
    /// One role string of `RbacPrincipal.IsInRole` (words joined by `+`).
    fn is_in_role(&self, role: &str) -> bool;
    /// ASP.NET `roles="a,b"`: any of the comma separated roles.
    fn is_in_any_role(&self, roles: &str) -> bool {
        roles.split(',').map(str::trim).filter(|r| !r.is_empty()).any(|r| self.is_in_role(r))
    }
}

/// Reads and caches the operator's configuration files of one request.
pub struct Config {
    pub dir: PathBuf,
    cache: RefCell<HashMap<PathBuf, Option<Xml>>>,
}

impl Config {
    pub fn new(dir: &Path) -> Config {
        Config { dir: dir.to_path_buf(), cache: RefCell::new(HashMap::new()) }
    }

    fn load(&self, p: &Path) -> Option<Xml> {
        if let Some(c) = self.cache.borrow().get(p) {
            return c.clone();
        }
        let x = std::fs::metadata(p).ok().filter(|m| m.is_file() && m.len() as usize <= super::markup::MAX_FILE).and_then(|_| std::fs::read(p).ok()).and_then(|b| parse_xml(String::from_utf8_lossy(&b).trim_start_matches('\u{feff}')).ok());
        self.cache.borrow_mut().insert(p.to_path_buf(), x.clone());
        x
    }

    /// `Web.config` of a directory below the application root (`rel` uses `/`, no `..`).
    fn dir_config(&self, rel: &str) -> Option<Xml> {
        if rel.split('/').any(|s| s == ".." || s == "." || s.contains('\\')) {
            return None;
        }
        let p = super::engine::resolve(&self.dir, rel)?;
        // Windows file names are case-insensitive: `Web.config` and `web.config` both occur in the original.
        for n in ["Web.config", "web.config"] {
            if let Some(x) = self.load(&p.join(n)) {
                return Some(x);
            }
        }
        None
    }

    /// The application's `Web.config`.
    pub fn web_config(&self) -> Option<Xml> {
        self.dir_config("")
    }

    pub fn app_settings(&self) -> HashMap<String, String> {
        let mut m = HashMap::new();
        if let Some(c) = self.dir_config("")
            && let Some(a) = c.path("appSettings")
        {
            for e in a.children.iter().filter(|e| e.name.eq_ignore_ascii_case("add")) {
                if let (Some(k), Some(v)) = (e.attr("key"), e.attr("value")) {
                    m.insert(k.to_ascii_lowercase(), v.to_owned());
                }
            }
        }
        m
    }

    pub fn site_map(&self) -> Option<Xml> {
        self.load(&self.dir.join("Web.sitemap"))
    }

    /// ASP.NET URL authorization for `rel` (path below the application root, e.g. `UsersGroups/Mailboxes.slab`) and a
    /// user: rules of the nearest `Web.config` first (a `<location path>` naming the file before the folder's own
    /// `<authorization>`), then the parents'; the first `allow` or `deny` that matches decides; no match allows.
    pub fn url_allowed(&self, roles: &dyn Roles, rel: &str) -> bool {
        let rel = rel.trim_start_matches('/');
        let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        // default deny: without a readable application `Web.config` nothing is allowed
        if self.dir_config("").is_none() {
            return false;
        }
        for depth in (0..segs.len().max(1)).rev() {
            // directory = first `depth` segments; the file is the rest
            let dir = segs[..depth].join("/");
            let rest = segs[depth..].join("/");
            let Some(cfg) = self.dir_config(&dir) else { continue };
            for loc in cfg.children.iter().filter(|c| c.name.eq_ignore_ascii_case("location")) {
                let p = loc.attr("path").unwrap_or("").trim_matches('/').replace('\\', "/");
                if !p.is_empty() && p.eq_ignore_ascii_case(&rest) && let Some(d) = decide(loc.path("system.web/authorization"), roles) {
                    return d;
                }
            }
            if let Some(d) = decide(cfg.path("system.web/authorization"), roles) {
                return d;
            }
        }
        true
    }
}

/// `Some(true)` allow, `Some(false)` deny, `None` no rule matched.
fn decide(auth: Option<&Xml>, roles: &dyn Roles) -> Option<bool> {
    for r in &auth?.children {
        let allow = r.name.eq_ignore_ascii_case("allow");
        if !allow && !r.name.eq_ignore_ascii_case("deny") {
            continue;
        }
        let users = r.attr("users").is_some_and(|u| u.split(',').any(|x| x.trim() == "*"));
        let by_role = r.attr("roles").is_some_and(|rl| roles.is_in_any_role(rl));
        if users || by_role {
            return Some(allow);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct R(Vec<&'static str>);
    impl Roles for R {
        fn is_in_role(&self, role: &str) -> bool {
            self.0.contains(&role)
        }
    }

    fn setup() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Web.config"), "<configuration><system.web><authorization><allow roles=\"Admin,MyBaseOptions\"/><deny users=\"*\"/></authorization></system.web></configuration>").unwrap();
        std::fs::create_dir(d.path().join("Sub")).unwrap();
        std::fs::write(d.path().join("Sub/Web.config"), "<configuration><location path=\"A.aspx\"><system.web><authorization><allow roles=\"ControlPanelAdmin\"/><deny users=\"*\"/></authorization></system.web></location></configuration>").unwrap();
        d
    }

    #[test]
    fn location_rules_beat_the_default_and_first_match_wins() {
        let d = setup();
        let c = Config::new(d.path());
        let admin = R(vec!["Admin", "ControlPanelAdmin"]);
        let user = R(vec!["MyBaseOptions"]);
        let none = R(vec![]);
        assert!(c.url_allowed(&admin, "Sub/A.aspx"));
        assert!(!c.url_allowed(&user, "Sub/A.aspx"), "the location denies everybody else");
        assert!(c.url_allowed(&user, "Sub/B.aspx"), "no location: the application default");
        assert!(c.url_allowed(&user, "default.aspx"));
        assert!(!c.url_allowed(&none, "default.aspx"));
    }

    #[test]
    fn broken_config_allows_nothing() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Web.config"), "<configuration><oops>").unwrap();
        let c = Config::new(d.path());
        assert!(!c.url_allowed(&R(vec![]), "x.aspx"), "an unreadable application config allows nothing");
        assert!(c.app_settings().is_empty());
    }
}
