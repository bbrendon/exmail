//! The WebForms subset the control panel's pages need (plan slice 6). The pages (`.aspx`, `.ascx`, `.master`) are the
//! operator's own files, read at run time from `[ecp] client_dir`; the controls' output is ported from
//! `Microsoft.Exchange.Management.ControlPanel*`. Anything the engine does not know is refused ([`Unsupported`]), never run.

mod account;
mod authz;
mod bulk;
pub mod browser;
mod uplevel;
mod code;
mod ecp;
mod engine;
mod markup;
mod mobile;
mod options;
mod options_controls;
mod options_multi;
mod render;
mod shell;
mod slab;
mod slabtable;
mod slabcode;
mod cmds;
pub(crate) mod countries;
mod dialog;
mod ddgctl;
mod eac_flights;
mod editors;
mod calendar_ui;
mod codebehind;
mod delivery;
mod delivery_pages;
mod inboxrules_catalog;
mod inboxrules_ui;
mod rule_description;
pub(crate) mod regional_ui;
mod regional_cultures;
mod inputs;
mod mailflow;
mod connectors;
mod rules;
mod rules_tr;
mod rules_tr_data;
#[cfg(test)]
mod tests_tr;
pub(crate) mod sprites;
mod walkctl;
mod morectl;
mod dockpanel;
mod writer;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_mailflow;
#[cfg(test)]
mod tests_groups;
#[cfg(test)]
mod tests_mobile;
mod servers;
#[cfg(test)]
mod tests_walk;
#[cfg(test)]
mod tests_nav;
#[cfg(test)]
mod tests_servers;
#[cfg(test)]
mod tests_uplevel;
#[cfg(test)]
mod tests_vdirs;
mod vdirs;
#[cfg(test)]
mod tests_pickers;
mod perm;
mod pickers;
#[cfg(test)]
mod tests_perm;

pub use engine::{Env, StringTable};
pub use engine::Unsupported;
pub use pickers::{BAD_QUERY, BAD_REQUEST};
pub use shell::render_page_for;

/// ASP.NET URL authorization of `rel` (below `/ecp/`) for the user's roles.
pub fn url_allowed(client_dir: &std::path::Path, roles: &EcpRoles<'_>, rel: &str) -> bool {
    authz::Config::new(client_dir).url_allowed(roles, rel)
}

use ex_directory::rbac_query::RbacContext;

/// The `RbacPrincipal` of the control panel: the user's roles plus the words `RbacModule` registers.
pub struct EcpRoles<'a> {
    pub ctx: &'a RbacContext,
    pub client_dir: &'a std::path::Path,
}

impl EcpRoles<'_> {
    /// One word.
    fn word(&self, w: &str) -> bool {
        let (neg, name) = match w.strip_prefix('!') {
            Some(r) => (true, r),
            None => (false, w),
        };
        let v = match name {
            "ControlPanelAdmin" => self.ctx.allows("OrgMgmControlPanel") && self.ctx.allows("Admin"),
            "HybridAdmin" => self.word("ControlPanelAdmin") && (self.word("XPremiseEnt") || self.word("LiveID")),
            "XPremiseEnt" | "XPremiseDC" => false,
            "Onboarding" => self.url_access("Migration/NewMigrationBatch.aspx"),
            "SetupHybridConfiguration" => self.url_access("Hybrid/HybridConfiguration.slab"),
            other => match other.strip_prefix("Eac.") {
                Some(flight) => eac_flights::enabled(flight),
                None => return self.ctx.is_in_query(w).unwrap_or(false) && !other.is_empty(),
            },
        };
        v != neg
    }

    fn url_access(&self, rel: &str) -> bool {
        authz::Config::new(self.client_dir).url_allowed(&PlainRoles(self.ctx), rel)
    }
}

struct PlainRoles<'a>(&'a RbacContext);

impl authz::Roles for PlainRoles<'_> {
    fn is_in_role(&self, role: &str) -> bool {
        self.0.allows(role)
    }
}

impl authz::Roles for EcpRoles<'_> {
    fn is_in_role(&self, role: &str) -> bool {
        if role.is_empty() {
            return false;
        }
        role.split('+').filter(|p| !p.is_empty()).all(|p| self.word(p))
    }
}

/// The control panel's strings of one culture, from the operator's resource files (slice 5).
pub struct ResourceStrings<'a> {
    pub client_dir: &'a std::path::Path,
    pub culture: &'a str,
}

impl StringTable for ResourceStrings<'_> {
    fn get(&self, table: &str, key: &str) -> Option<String> {
        // `Microsoft.Exchange.Clients.Strings` (the OWA assemblies' shared texts) is its own assembly, not one of the control panel
        if table == "Clients" {
            return crate::resources::clients_string(self.client_dir, self.culture, key);
        }
        // `RulesTasksStrings` (the texts of the rule enums) lives in `Microsoft.Exchange.Core.Strings.dll`
        if table == "RulesTasks" {
            return crate::resources::rules_tasks_string(self.client_dir, self.culture, key);
        }
        if table == "Server" {
            return crate::resources::server_string(self.client_dir, self.culture, key);
        }
        // `RulesStrings` of the rules library (the texts of `RuleMode`, `RuleErrorAction`)
        if table == "Rules" {
            return crate::resources::rules_string(self.client_dir, self.culture, key);
        }
        if table == "TransportRules" {
            return crate::resources::transport_rules_string(self.client_dir, self.culture, key);
        }
        crate::resources::strings(self.client_dir, self.culture, table, key)
    }
}

#[cfg(test)]
mod options_tests;
#[cfg(test)]
mod options_pages_tests;
#[cfg(test)]
mod tests_account;
#[cfg(test)]
mod tests_delivery;
#[cfg(test)]
mod inboxrules_ui_tests;
#[cfg(test)]
mod calendar_ui_tests;
#[cfg(test)]
mod regional_ui_tests;
