//! The Exchange Management Shell commands of `exmail`: `exmail New-Mailbox -Shared -Name help ...`.
//!
//! Every command mirrors the cmdlet of Exchange Server 2016/2019 with the parameters this server can honour: the
//! names, parameter sets, mandatory parameters, defaults, validation and error texts follow the original, the output is
//! the cmdlet's default table (or list). Arguments are parsed like PowerShell does: `-Name value`, `-Switch`,
//! `-Param:$true`, comma lists, `@{Add=...;Remove=...}`. See `docs/admin.md`.

mod accepteddomain;
mod acmeconfig;
mod server;
mod servers;
mod activesync;
mod activesync_legacy;
mod mobilepolicy;
mod restrictions;
mod antiphish;
mod args;
mod binding_texts;
mod autoreply;
mod disconnected;
mod dkim;
mod groupself;
mod useroptions;
mod calendarconfig;
mod certificate;
mod calendar;
mod common;
mod deviceclass;
mod ddg;
mod fmt;
mod groups;
mod groupdlg;
mod guard;
mod inboxrule;
pub mod invoke;
mod lookup;
mod mailbox;
mod mailtip;
mod mailboxfolder;
mod mailmessage;
mod messagecategory;
mod archive;
mod mobile;
pub(crate) mod moderation;
mod oab;
mod ou;
mod upnsuffix;
mod oauth;
mod owavdir;
mod perms;
mod popimap;
mod public;
mod public_set;
mod queue;
pub mod tracking_report;
mod quota;
mod receiveconnector;
mod photo;
mod rbac;
mod roles;
mod remotedomain;
mod retention;
pub(crate) mod selfservice;
mod sendconnector;
mod specs;
mod vdir;
pub use vdir::PROMPT_FAILED;
pub use server::is_this_server;
pub use disconnected::disabled_users;
mod transportconfig;
mod journalrule;
mod transportrule;

pub use useroptions::flags_names;
pub use ou::container_guid_of;

/// The `MailboxFolderMemberRights` bits of `-AccessRights` words; `None` when a word is unknown.
pub fn folder_rights_bits(words: &[String]) -> Option<u32> {
    perms::parse_rights(words).ok()
}
pub use calendarconfig::work_hours_zone;
pub use args::{Bound, Kind, Param, Spec, Value, bind, bind_values};
pub use fmt::{Cell, Format, Obj, View};
pub use certificate::{AcmeState, Certificates, FoundCertificate, FoundCertificates, Wait};
pub use dkim::DkimKeys;
pub use inboxrule::{BlobState, InboxRules};
pub use selfservice::{
    CONTACT_PROPS, DELIVER_TO_MAILBOX_AND_FORWARD, FORWARDING_ADDRESS, FORWARDING_SMTP_ADDRESS, OwnMailbox, mailbox_rights_of, own_mailbox, set_contact_info, set_forwarding,
    user_attributes,
};
pub use mobile::{
    BoxFut, LogMailed, MobileDeviceInfo, MobileDeviceStats, MobileDevices, WipeCancel, WipeStart,
    mobile_device_statistics,
};

use crate::snapshot::Snapshot;
use ex_store::Store;
use std::io::Write;

/// An error shown to the administrator, with the text Exchange shows.
///
/// `.1` is the name of the parameter the error is about, when the binder or the cmdlet knows it (PowerShell's
/// `ErrorRecord.CategoryInfo`/`TargetObject` parameter); never parsed out of the text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Error(pub String, pub Option<&'static str>);

impl Error {
    pub fn new(s: impl Into<String>) -> Error {
        Error(s.into(), None)
    }

    /// The error is about this parameter.
    pub fn with_param(mut self, name: &'static str) -> Error {
        self.1 = Some(name);
        self
    }
}

impl From<ex_store::Error> for Error {
    fn from(e: ex_store::Error) -> Error {
        Error(e.to_string(), None)
    }
}

/// The NT hash of a password (MD4 of its UTF-16LE text), as stored beside the password hash.
pub type NtHashFn = Box<dyn Fn(&str) -> [u8; 16] + Send + Sync>;

/// What the commands need to know about the deployment.
pub struct Env {
    /// The server's host name (`Server`, and the domain controller in messages).
    pub hostname: String,
    /// Accepted domains; the first is the default (`alias@domain` for new recipients).
    pub domains: Vec<String>,
    /// Hashes a password for the local login (`exmail user add` does the same).
    pub hash_password: Box<dyn Fn(&str) -> String + Send + Sync>,
    /// The NT hash of a password (MD4 of the UTF-16LE text), stored beside the password hash so NTLM can be verified.
    pub nt_hash: NtHashFn,
    /// The data directory of the server (the transport queue and the message tracking log live in it).
    pub data_dir: std::path::PathBuf,
    /// The ActiveSync device state (`ex-eas`); `None` where there is none (the device cmdlets then fail).
    pub devices: Option<std::sync::Arc<dyn MobileDevices>>,
    /// The Inbox rules of the mailboxes (`ex-ews` / `ex-owa` hold the conversion); `None` where there is none (the rule cmdlets then fail).
    pub inbox_rules: Option<std::sync::Arc<dyn InboxRules>>,
    /// Makes DKIM keys and looks for their DNS records (`ex-smtp`); `None` where there is none (the DKIM cmdlets then fail).
    pub dkim: Option<std::sync::Arc<dyn DkimKeys>>,
    /// The certificates of the server and the state of the automatic one (`ex-server`); `None` where there is none (the certificate cmdlets then fail).
    pub certificates: Option<std::sync::Arc<dyn Certificates>>,
}

impl Env {
    pub fn default_domain(&self) -> &str {
        self.domains.first().map(String::as_str).unwrap_or_else(|| {
            self.hostname
                .split_once('.')
                .map_or(self.hostname.as_str(), |(_, d)| d)
        })
    }

    /// `contoso.com/Users/name`: how Exchange shows an identity.
    pub fn identity(&self, name: &str) -> String {
        format!("{}/Users/{name}", self.default_domain())
    }

    /// The `DN` in "already exists" errors.
    pub fn dn(&self, name: &str) -> String {
        let dc: Vec<String> = self
            .default_domain()
            .split('.')
            .map(|l| format!("DC={l}"))
            .collect();
        format!("CN={name},CN=Users,{}", dc.join(","))
    }
}

/// Everything a command needs while it runs.
pub(crate) struct Ctx<'a> {
    pub store: &'a Store,
    pub env: &'a Env,
    pub warnings: Vec<String>,
    /// The roles of the user the cmdlet runs for (`invoke_as`); `None` is the local operator (no RBAC, no manager check).
    pub caller: Option<&'a crate::rbac_query::RbacContext>,
}

impl Ctx<'_> {
    /// The accepted domains, the default first (the cached set; the config file's domains where nothing is cached).
    pub fn accepted_names(&self) -> Vec<String> {
        match self.store.accepted_domains_cached() {
            Some(s) => s.names(),
            None => ex_store::accepted_domains::DomainSet::from_names(&self.env.domains).names(),
        }
    }

    pub async fn snapshot(&self) -> Result<Snapshot, Error> {
        let snap = Snapshot::build(self.store.directory_dump().await?);
        // The recipient properties need the domain of the local objects, the database and the archives.
        let database = self
            .store
            .dir_meta(ex_store::quota::db_keys::NAME)
            .await?
            .unwrap_or_else(|| "Mailbox Database".to_owned());
        Ok(snap.with_context(crate::PropContext {
            domain: self.env.default_domain().to_owned(),
            database,
            archives: self.store.active_archive_guids().await?,
        }))
    }

    pub fn warn(&mut self, text: impl Into<String>) {
        self.warnings.push(text.into());
    }
}

/// The result of a command: objects to show with the default view.
pub(crate) struct Out {
    pub objs: Vec<Obj>,
    pub view: View,
}

impl Out {
    pub fn none() -> Out {
        Out {
            objs: Vec::new(),
            view: View::default(),
        }
    }
    pub fn table(objs: Vec<Obj>, columns: &'static [&'static str]) -> Out {
        Out {
            objs,
            view: View {
                table: columns,
                list: &[],
            },
        }
    }
    pub fn list(objs: Vec<Obj>) -> Out {
        Out {
            objs,
            view: View::default(),
        }
    }
    /// A list of the named properties (a `ListControl` of the format file).
    pub fn list_of(objs: Vec<Obj>, names: &'static [&'static str]) -> Out {
        Out {
            objs,
            view: View {
                table: &[],
                list: names,
            },
        }
    }
}

/// The parameter names of every command, for the conformance test against the real cmdlets.
pub fn parameter_names() -> Vec<(&'static str, Vec<&'static str>)> {
    specs::all_params()
}

/// The names of the commands, for `exmail Get-Command`.
pub fn cmdlets() -> Vec<&'static str> {
    specs::names()
}

/// Splits `--fl [Prop,Prop]` / `--ft [Prop,Prop]` (the pipe to Format-List and Format-Table) off the arguments.
fn split_format(args: &[String]) -> (Vec<String>, Format) {
    let mut rest = Vec::new();
    let mut format = Format::Default;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_ascii_lowercase();
        if a == "--fl" || a == "--ft" {
            let mut props = Vec::new();
            if let Some(next) = args.get(i + 1).filter(|n| !n.starts_with('-')) {
                props = args::split_list(next);
                i += 1;
            }
            format = if a == "--fl" {
                Format::List(props)
            } else {
                Format::Table(props)
            };
        } else {
            rest.push(args[i].clone());
        }
        i += 1;
    }
    (rest, format)
}

/// Runs one command. `args[0]` is the cmdlet name. Output goes to `out`, warnings to `err`.
pub async fn run(
    store: &Store,
    env: &Env,
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), Error> {
    let Some(name) = args.first() else {
        return Err(Error::new(
            "exmail: a command name is required, e.g. `exmail Get-Mailbox`; `exmail Get-Command` lists them.",
        ));
    };
    let (rest, format) = split_format(&args[1..]);
    if name.eq_ignore_ascii_case("Get-Command") {
        let objs: Vec<Obj> = specs::names()
            .into_iter()
            .map(|n| Obj::new().with("Name", Cell::text(n)))
            .collect();
        return fmt::write(
            out,
            &objs,
            &View {
                table: &["Name"],
                list: &[],
            },
            &format,
        );
    }
    let Some((canonical, spec)) = specs::find(name) else {
        return Err(Error::new(format!(
            "The term '{name}' is not recognized as the name of a cmdlet, function, script file, or operable program. Check the spelling of the name, or if a path was included, verify that the path is correct and try again."
        )));
    };
    let bound = bind(spec, &rest)?;
    let mut ctx = Ctx {
        store,
        env,
        warnings: Vec::new(),
        caller: None,
    };
    if bound.bool("WhatIf") == Some(true) {
        let target = bound.str("Identity").or(bound.str("Name")).or(bound.str("StoreMailboxIdentity")).or(bound.str("DomainName")).unwrap_or("");
        let what = disconnected::confirmation(canonical, &bound)
            .unwrap_or_else(|| format!("Performing the operation \"{canonical}\" on target \"{target}\"."));
        writeln!(out, "What if: {what}").map_err(|e| Error::new(e.to_string()))?;
        return Ok(());
    }
    let result = dispatch(&mut ctx, canonical, bound).await;
    for w in &ctx.warnings {
        let _ = writeln!(err, "WARNING: {w}");
    }
    let o = result?;
    fmt::write(out, &o.objs, &o.view, &format)
}

/// Builds a cmdlet's future in a frame of its own and keeps it on the heap: in a debug build the futures of all the
/// arms of [`dispatch`] would otherwise take room in its frame together, more than a thread of 2 MiB has.
fn boxed<F: std::future::Future>(make: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(make())
}

async fn dispatch(ctx: &mut Ctx<'_>, name: &str, b: Bound) -> Result<Out, Error> {
    match name {
        "New-Mailbox" => boxed(|| mailbox::new_mailbox(ctx, b)).await,
        "Set-Mailbox" => boxed(|| mailbox::set_mailbox(ctx, b)).await,
        "Get-Mailbox" => boxed(|| mailbox::get_mailbox(ctx, b)).await,
        "Get-MailboxStatistics" => boxed(|| quota::get_mailbox_statistics(ctx, b)).await,
        "Get-MailboxFolder" => boxed(|| mailboxfolder::get_mailbox_folder(ctx, b)).await,
        "Get-MessageCategory" => boxed(|| messagecategory::get_message_category(ctx, b)).await,
        "New-MailboxFolder" => boxed(|| mailboxfolder::new_mailbox_folder(ctx, b)).await,
        "New-MailMessage" => boxed(|| mailmessage::new_mail_message(ctx, b)).await,
        "Get-MailboxFolderStatistics" => boxed(|| quota::get_mailbox_folder_statistics(ctx, b)).await,
        "Get-MailboxDatabase" => boxed(|| quota::get_mailbox_database(ctx, b)).await,
        "Set-MailboxDatabase" => boxed(|| quota::set_mailbox_database(ctx, b)).await,
        "Remove-Mailbox" => boxed(|| mailbox::remove_mailbox(ctx, b)).await,
        "Get-Contact" => boxed(|| mailbox::get_plain_contact(ctx, b)).await,
        "Set-Contact" => boxed(|| mailbox::set_plain_contact(ctx, b)).await,
        "Enable-Mailbox" => boxed(|| archive::enable_mailbox(ctx, b)).await,
        "Disable-Mailbox" => boxed(|| archive::disable_mailbox(ctx, b)).await,
        "Connect-Mailbox" => boxed(|| disconnected::connect(ctx, b)).await,
        "Remove-StoreMailbox" => boxed(|| disconnected::remove_store_mailbox(ctx, b)).await,
        "Get-User" => boxed(|| mailbox::get_user(ctx, b)).await,
        "Set-User" => boxed(|| mailbox::set_user(ctx, b)).await,
        "Get-Recipient" => boxed(|| mailbox::get_recipient(ctx, b)).await,
        "New-MailContact" => boxed(|| mailbox::new_contact(ctx, b, false)).await,
        "New-MailUser" => boxed(|| mailbox::new_contact(ctx, b, true)).await,
        "Set-MailContact" => boxed(|| mailbox::set_contact(ctx, b, false)).await,
        "Set-MailUser" => boxed(|| mailbox::set_contact(ctx, b, true)).await,
        "Get-MailContact" => boxed(|| mailbox::get_contact(ctx, b, false)).await,
        "Get-MailUser" => boxed(|| mailbox::get_contact(ctx, b, true)).await,
        "Remove-MailContact" => boxed(|| mailbox::remove_contact(ctx, b, false)).await,
        "Remove-MailUser" => boxed(|| mailbox::remove_contact(ctx, b, true)).await,
        "New-DistributionGroup" => boxed(|| groups::new_group(ctx, b)).await,
        "Set-DistributionGroup" => boxed(|| groups::set_group(ctx, b)).await,
        "Get-DistributionGroup" => boxed(|| groups::get_group(ctx, b)).await,
        "Get-Group" => boxed(|| groupdlg::get_group(ctx, b)).await,
        "Set-Group" => boxed(|| groupdlg::set_group(ctx, b)).await,
        "Update-DistributionGroupMember" => boxed(|| groupdlg::update_members(ctx, b)).await,
        "Remove-DistributionGroup" => boxed(|| groups::remove_group(ctx, b)).await,
        "Add-DistributionGroupMember" if !b.has("Member") => boxed(|| groupself::add_self(ctx, b)).await,
        "Add-DistributionGroupMember" => boxed(|| groups::add_member(ctx, b)).await,
        "Remove-DistributionGroupMember" if !b.has("Member") => boxed(|| groupself::remove_self(ctx, b)).await,
        "Remove-DistributionGroupMember" => boxed(|| groups::remove_member(ctx, b)).await,
        "Get-DistributionGroupMember" => boxed(|| groups::get_members(ctx, b)).await,
        "New-DynamicDistributionGroup" => boxed(|| ddg::new_ddg(ctx, b)).await,
        "Set-DynamicDistributionGroup" => boxed(|| ddg::set_ddg(ctx, b)).await,
        "Get-DynamicDistributionGroup" => boxed(|| ddg::get_ddg(ctx, b)).await,
        "Remove-DynamicDistributionGroup" => boxed(|| ddg::remove_ddg(ctx, b)).await,
        "Add-MailboxPermission" => boxed(|| perms::add_mailbox_permission(ctx, b)).await,
        "Remove-MailboxPermission" => boxed(|| perms::remove_mailbox_permission(ctx, b)).await,
        "Get-MailboxPermission" => boxed(|| perms::get_mailbox_permission(ctx, b)).await,
        "Add-ADPermission" => boxed(|| perms::add_ad_permission(ctx, b)).await,
        "Remove-ADPermission" => boxed(|| perms::remove_ad_permission(ctx, b)).await,
        "Get-ADPermission" => boxed(|| perms::get_ad_permission(ctx, b)).await,
        "Add-RecipientPermission" => boxed(|| perms::add_recipient_permission(ctx, b)).await,
        "Remove-RecipientPermission" => boxed(|| perms::remove_recipient_permission(ctx, b)).await,
        "Get-RecipientPermission" => boxed(|| perms::get_recipient_permission(ctx, b)).await,
        "Add-MailboxFolderPermission" => boxed(|| perms::add_folder_permission(ctx, b)).await,
        "Set-MailboxFolderPermission" => boxed(|| perms::set_folder_permission(ctx, b)).await,
        "Remove-MailboxFolderPermission" => boxed(|| perms::remove_folder_permission(ctx, b)).await,
        "Get-MailboxFolderPermission" => boxed(|| perms::get_folder_permission(ctx, b)).await,
        "Get-MailboxAutoReplyConfiguration" => {
            autoreply::get_mailbox_auto_reply_configuration(ctx, b).await
        }
        "Set-MailboxAutoReplyConfiguration" => {
            autoreply::set_mailbox_auto_reply_configuration(ctx, b).await
        }
        "Get-AcmeConfig" => boxed(|| acmeconfig::get_config(ctx, b)).await,
        "Set-AcmeConfig" => boxed(|| acmeconfig::set_config(ctx, b)).await,
        "Get-ExchangeCertificate" => boxed(|| certificate::get_certificate(ctx, b)).await,
        "New-ExchangeCertificate" => boxed(|| certificate::new_certificate(ctx, b)).await,
        "Get-AntiPhishPolicy" => boxed(|| antiphish::get_policy(ctx, b)).await,
        "Set-AntiPhishPolicy" => boxed(|| antiphish::set_policy(ctx, b)).await,
        "Get-DkimSigningConfig" => boxed(|| dkim::get_config(ctx, b)).await,
        "New-DkimSigningConfig" => boxed(|| dkim::new_config(ctx, b)).await,
        "Set-DkimSigningConfig" => boxed(|| dkim::set_config(ctx, b)).await,
        "Rotate-DkimSigningConfig" => boxed(|| dkim::rotate_config(ctx, b)).await,
        "Get-MailboxRegionalConfiguration" => boxed(|| useroptions::get_regional(ctx, b)).await,
        "Set-MailboxRegionalConfiguration" => boxed(|| useroptions::set_regional(ctx, b)).await,
        "Get-MailboxMessageConfiguration" => boxed(|| useroptions::get_message(ctx, b)).await,
        "Set-MailboxMessageConfiguration" => boxed(|| useroptions::set_message(ctx, b)).await,
        "Get-MailboxCalendarConfiguration" => boxed(|| calendarconfig::get_calendar(ctx, b)).await,
        "Set-MailboxCalendarConfiguration" => boxed(|| calendarconfig::set_calendar(ctx, b)).await,
        "Set-CalendarProcessing" => boxed(|| calendar::set_calendar_processing(ctx, b)).await,
        "Get-CalendarProcessing" => boxed(|| calendar::get_calendar_processing(ctx, b)).await,
        "Set-MailboxJunkEmailConfiguration" => boxed(|| calendar::set_junk(ctx, b)).await,
        "Get-MailboxJunkEmailConfiguration" => boxed(|| calendar::get_junk(ctx, b)).await,
        "New-PublicFolder" => boxed(|| public::new_public_folder(ctx, b)).await,
        "Get-PublicFolder" => boxed(|| public::get_public_folder(ctx, b)).await,
        "Set-PublicFolder" => boxed(|| public_set::set_public_folder(ctx, b)).await,
        "Set-MailPublicFolder" => boxed(|| public_set::set_mail_public_folder(ctx, b)).await,
        "Remove-PublicFolder" => boxed(|| public::remove_public_folder(ctx, b)).await,
        "Get-PublicFolderStatistics" => boxed(|| public::get_pf_statistics(ctx, b)).await,
        "Enable-MailPublicFolder" => boxed(|| public::enable_mail_public_folder(ctx, b)).await,
        "Disable-MailPublicFolder" => boxed(|| public::disable_mail_public_folder(ctx, b)).await,
        "Get-MailPublicFolder" => boxed(|| public::get_mail_public_folder(ctx, b)).await,
        "Add-PublicFolderClientPermission" => boxed(|| public::add_pf_permission(ctx, b)).await,
        "Remove-PublicFolderClientPermission" => boxed(|| public::remove_pf_permission(ctx, b)).await,
        "Get-PublicFolderClientPermission" => boxed(|| public::get_pf_permission(ctx, b)).await,
        "New-AuthServer" => boxed(|| oauth::new_auth_server(ctx, b)).await,
        "Get-AuthServer" => boxed(|| oauth::get_auth_server(ctx, b)).await,
        "Set-AuthServer" => boxed(|| oauth::set_auth_server(ctx, b)).await,
        "Remove-AuthServer" => boxed(|| oauth::remove_auth_server(ctx, b)).await,
        "New-AuthenticationPolicy" => boxed(|| oauth::new_auth_policy(ctx, b)).await,
        "Get-AuthenticationPolicy" => boxed(|| oauth::get_auth_policy(ctx, b)).await,
        "Set-AuthenticationPolicy" => boxed(|| oauth::set_auth_policy(ctx, b)).await,
        "Remove-AuthenticationPolicy" => boxed(|| oauth::remove_auth_policy(ctx, b)).await,
        "Get-OrganizationConfig" => boxed(|| oauth::get_organization_config(ctx, b)).await,
        "Set-OrganizationConfig" => boxed(|| oauth::set_organization_config(ctx, b)).await,
        "New-SendConnector" => boxed(|| sendconnector::new_send_connector(ctx, b)).await,
        "Get-SendConnector" => boxed(|| sendconnector::get_send_connector(ctx, b)).await,
        "Set-SendConnector" => boxed(|| sendconnector::set_send_connector(ctx, b)).await,
        "Remove-SendConnector" => boxed(|| sendconnector::remove_send_connector(ctx, b)).await,
        "New-ReceiveConnector" => boxed(|| receiveconnector::new_receive_connector(ctx, b)).await,
        "Get-ReceiveConnector" => boxed(|| receiveconnector::get_receive_connector(ctx, b)).await,
        "Set-ReceiveConnector" => boxed(|| receiveconnector::set_receive_connector(ctx, b)).await,
        "Remove-ReceiveConnector" => boxed(|| receiveconnector::remove_receive_connector(ctx, b)).await,
        "Get-TransportConfig" => boxed(|| transportconfig::get_transport_config(ctx, b)).await,
        "Get-UserPhoto" => boxed(|| photo::get_user_photo(ctx, b)).await,
        "Set-UserPhoto" => boxed(|| photo::set_user_photo(ctx, b)).await,
        "Remove-UserPhoto" => boxed(|| photo::remove_user_photo(ctx, b)).await,
        "New-ManagementRoleAssignment" => boxed(|| rbac::new_assignment(ctx, b)).await,
        "Get-ManagementRoleAssignment" => boxed(|| rbac::get_assignment(ctx, b)).await,
        "Remove-ManagementRoleAssignment" => boxed(|| rbac::remove_assignment(ctx, b)).await,
        "Set-ManagementRoleAssignment" => boxed(|| rbac::set_assignment(ctx, b)).await,
        "New-ManagementScope" => boxed(|| rbac::new_scope(ctx, b)).await,
        "Get-ManagementScope" => boxed(|| rbac::get_scope(ctx, b)).await,
        "Remove-ManagementScope" => boxed(|| rbac::remove_scope(ctx, b)).await,
        "Get-ManagementRole" => boxed(|| roles::get_management_role(ctx, b)).await,
        "Get-RoleGroup" => boxed(|| roles::get_role_group(ctx, b)).await,
        "New-RoleGroup" => boxed(|| roles::new_role_group(ctx, b)).await,
        "Set-RoleGroup" => boxed(|| roles::set_role_group(ctx, b)).await,
        "Remove-RoleGroup" => boxed(|| roles::remove_role_group(ctx, b)).await,
        "Add-RoleGroupMember" => boxed(|| roles::add_role_group_member(ctx, b)).await,
        "Remove-RoleGroupMember" => boxed(|| roles::remove_role_group_member(ctx, b)).await,
        "Update-RoleGroupMember" => boxed(|| roles::update_role_group_member(ctx, b)).await,
        "Get-RoleGroupMember" => boxed(|| roles::get_role_group_member(ctx, b)).await,
        "Get-RoleAssignmentPolicy" => boxed(|| roles::get_role_assignment_policy(ctx, b)).await,
        "New-RoleAssignmentPolicy" => boxed(|| roles::new_role_assignment_policy(ctx, b)).await,
        "Remove-RoleAssignmentPolicy" => boxed(|| roles::remove_role_assignment_policy(ctx, b)).await,
        "Set-RoleAssignmentPolicy" => boxed(|| roles::set_role_assignment_policy(ctx, b)).await,
        "New-RetentionPolicyTag" => boxed(|| retention::new_retention_policy_tag(ctx, b)).await,
        "Get-RetentionPolicyTag" => boxed(|| retention::get_retention_policy_tag(ctx, b)).await,
        "Set-RetentionPolicyTag" => boxed(|| retention::set_retention_policy_tag(ctx, b)).await,
        "Remove-RetentionPolicyTag" => boxed(|| retention::remove_retention_policy_tag(ctx, b)).await,
        "New-RetentionPolicy" => boxed(|| retention::new_retention_policy(ctx, b)).await,
        "Get-RetentionPolicy" => boxed(|| retention::get_retention_policy(ctx, b)).await,
        "Set-RetentionPolicy" => boxed(|| retention::set_retention_policy(ctx, b)).await,
        "Remove-RetentionPolicy" => boxed(|| retention::remove_retention_policy(ctx, b)).await,
        "Start-ManagedFolderAssistant" => boxed(|| retention::start_managed_folder_assistant(ctx, b)).await,
        "Get-MailboxServer" => boxed(|| servers::get_mailbox_server(ctx, b)).await,
        "Get-ClientAccessService" => boxed(|| servers::get_client_access_service(ctx, b)).await,
        "Get-MailboxDatabaseCopyStatus" => boxed(|| servers::get_mailbox_database_copy_status(ctx, b)).await,
        "Get-ExchangeServer" => boxed(|| server::get_exchange_server(ctx, b)).await,
        "Get-SecurityPrincipal" => boxed(|| server::get_security_principal(ctx, b)).await,
        "Enable-MailUser" => boxed(|| upnsuffix::enable_mail_user(ctx, b)).await,
        "Get-OrganizationalUnit" => ou::get(ctx, &b),
        "Get-UserPrincipalNamesSuffix" => boxed(|| upnsuffix::get_upn_suffix(ctx, b)).await,
        "Get-AcceptedDomain" => boxed(|| accepteddomain::get_accepted_domain(ctx, b)).await,
        "New-AcceptedDomain" => boxed(|| accepteddomain::new_accepted_domain(ctx, b)).await,
        "Set-AcceptedDomain" => boxed(|| accepteddomain::set_accepted_domain(ctx, b)).await,
        "Remove-AcceptedDomain" => boxed(|| accepteddomain::remove_accepted_domain(ctx, b)).await,
        "Get-RemoteDomain" => boxed(|| remotedomain::get_remote_domain(ctx, b)).await,
        "Set-RemoteDomain" => boxed(|| remotedomain::set_remote_domain(ctx, b)).await,
        "New-RemoteDomain" => boxed(|| remotedomain::new_remote_domain(ctx, b)).await,
        "Remove-RemoteDomain" => boxed(|| remotedomain::remove_remote_domain(ctx, b)).await,
        "New-JournalRule" => boxed(|| journalrule::new_journal_rule(ctx, b)).await,
        "Get-JournalRule" => boxed(|| journalrule::get_journal_rule(ctx, b)).await,
        "Set-JournalRule" => boxed(|| journalrule::set_journal_rule(ctx, b)).await,
        "Remove-JournalRule" => boxed(|| journalrule::remove_journal_rule(ctx, b)).await,
        "Enable-JournalRule" => boxed(|| journalrule::enable_journal_rule(ctx, b)).await,
        "Disable-JournalRule" => boxed(|| journalrule::disable_journal_rule(ctx, b)).await,
        "Get-TransportRule" => boxed(|| transportrule::get_transport_rule(ctx, b)).await,
        "New-TransportRule" => boxed(|| transportrule::new_transport_rule(ctx, b)).await,
        "Set-TransportRule" => boxed(|| transportrule::set_transport_rule(ctx, b)).await,
        "Remove-TransportRule" => boxed(|| transportrule::remove_transport_rule(ctx, b)).await,
        "Enable-TransportRule" => boxed(|| transportrule::enable_transport_rule(ctx, b)).await,
        "Disable-TransportRule" => boxed(|| transportrule::disable_transport_rule(ctx, b)).await,
        "Set-TransportConfig" => boxed(|| transportconfig::set_transport_config(ctx, b)).await,
        "Get-OfflineAddressBook" => boxed(|| oab::get_oab(ctx, b)).await,
        "Update-OfflineAddressBook" => boxed(|| oab::update_oab(ctx, b)).await,
        "Get-PopSettings" => boxed(|| popimap::get_settings(ctx, b, crate::popimap::Protocol::Pop)).await,
        "Set-PopSettings" => boxed(|| popimap::set_settings(ctx, b, crate::popimap::Protocol::Pop)).await,
        "Get-ImapSettings" => boxed(|| popimap::get_settings(ctx, b, crate::popimap::Protocol::Imap)).await,
        "Set-ImapSettings" => boxed(|| popimap::set_settings(ctx, b, crate::popimap::Protocol::Imap)).await,
        "Get-CASMailbox" => boxed(|| popimap::get_cas_mailbox(ctx, b)).await,
        "Set-CASMailbox" => boxed(|| popimap::set_cas_mailbox(ctx, b)).await,
        "Get-MobileDeviceMailboxPolicy" => boxed(|| mobilepolicy::get(ctx, b)).await,
        "New-MobileDeviceMailboxPolicy" => boxed(|| mobilepolicy::new(ctx, b)).await,
        "Set-MobileDeviceMailboxPolicy" => boxed(|| mobilepolicy::set(ctx, b)).await,
        "Remove-MobileDeviceMailboxPolicy" => boxed(|| mobilepolicy::remove(ctx, b)).await,
        "Get-ActiveSyncOrganizationSettings" => boxed(|| activesync::get_org_settings(ctx, b)).await,
        "Set-ActiveSyncOrganizationSettings" => boxed(|| activesync::set_org_settings(ctx, b)).await,
        "New-ActiveSyncDeviceAccessRule" => boxed(|| activesync::new_rule(ctx, b)).await,
        "Get-ActiveSyncDeviceClass" => boxed(|| deviceclass::get_class(ctx, b)).await,
        "Get-ActiveSyncDeviceAccessRule" => boxed(|| activesync::get_rule(ctx, b)).await,
        "Set-ActiveSyncDeviceAccessRule" => boxed(|| activesync::set_rule(ctx, b)).await,
        "Remove-ActiveSyncDeviceAccessRule" => boxed(|| activesync::remove_rule(ctx, b)).await,
        "Get-ActiveSyncDevice" => boxed(|| activesync_legacy::get_device(ctx, b)).await,
        "Get-ActiveSyncDeviceStatistics" => boxed(|| activesync_legacy::get_statistics(ctx, b)).await,
        "Clear-ActiveSyncDevice" => boxed(|| activesync_legacy::clear_device(ctx, b)).await,
        "Remove-ActiveSyncDevice" => boxed(|| activesync_legacy::remove_device(ctx, b)).await,
        "Get-ActiveSyncMailboxPolicy" => boxed(|| activesync_legacy::get_policy(ctx, b)).await,
        "New-ActiveSyncMailboxPolicy" => boxed(|| activesync_legacy::new_policy(ctx, b)).await,
        "Set-ActiveSyncMailboxPolicy" => boxed(|| activesync_legacy::set_policy(ctx, b)).await,
        "Remove-ActiveSyncMailboxPolicy" => boxed(|| activesync_legacy::remove_policy(ctx, b)).await,
        "Get-MobileDevice" => boxed(|| mobile::get_mobile_device(ctx, b)).await,
        "Get-MobileDeviceStatistics" => boxed(|| mobile::get_mobile_device_statistics(ctx, b)).await,
        "Clear-MobileDevice" => boxed(|| mobile::clear_mobile_device(ctx, b)).await,
        "Remove-MobileDevice" => boxed(|| mobile::remove_mobile_device(ctx, b)).await,
        "Get-InboxRule" => boxed(|| inboxrule::get_inbox_rule(ctx, b)).await,
        "New-InboxRule" => boxed(|| inboxrule::new_inbox_rule(ctx, b)).await,
        "Set-InboxRule" => boxed(|| inboxrule::set_inbox_rule(ctx, b)).await,
        "Remove-InboxRule" => boxed(|| inboxrule::remove_inbox_rule(ctx, b)).await,
        "Enable-InboxRule" => boxed(|| inboxrule::enable_inbox_rule(ctx, b, true)).await,
        "Disable-InboxRule" => boxed(|| inboxrule::enable_inbox_rule(ctx, b, false)).await,
        "Get-OwaVirtualDirectory" => boxed(|| owavdir::get_owa_virtual_directory(ctx, b)).await,
        "Set-OwaVirtualDirectory" => boxed(|| owavdir::set_owa_virtual_directory(ctx, b)).await,
        "Get-AutodiscoverVirtualDirectory" => boxed(|| vdir::get(ctx, b, "autodiscover")).await,
        "Set-AutodiscoverVirtualDirectory" => boxed(|| vdir::set(ctx, b, "autodiscover")).await,
        "Get-WebServicesVirtualDirectory" => boxed(|| vdir::get(ctx, b, "ews")).await,
        "Set-WebServicesVirtualDirectory" => boxed(|| vdir::set(ctx, b, "ews")).await,
        "Get-OabVirtualDirectory" => boxed(|| vdir::get(ctx, b, "oab")).await,
        "Set-OabVirtualDirectory" => boxed(|| vdir::set(ctx, b, "oab")).await,
        "Get-MapiVirtualDirectory" => boxed(|| vdir::get(ctx, b, "mapi")).await,
        "Set-MapiVirtualDirectory" => boxed(|| vdir::set(ctx, b, "mapi")).await,
        "Get-ActiveSyncVirtualDirectory" => boxed(|| vdir::get_activesync(ctx, b)).await,
        "Get-EcpVirtualDirectory" => boxed(|| vdir::get(ctx, b, "ecp")).await,
        "Get-PowerShellVirtualDirectory" => boxed(|| vdir::get_powershell(ctx, b)).await,
        "Set-ActiveSyncVirtualDirectory" => boxed(|| vdir::set_activesync(ctx, b)).await,
        "Set-EcpVirtualDirectory" => boxed(|| vdir::set(ctx, b, "ecp")).await,
        "Get-Queue" => boxed(|| queue::get_queue(ctx, b)).await,
        "Get-Message" => boxed(|| queue::get_message(ctx, b)).await,
        "Retry-Queue" => boxed(|| queue::retry_queue(ctx, b)).await,
        "Suspend-Message" => boxed(|| queue::suspend_message(ctx, b)).await,
        "Resume-Message" => boxed(|| queue::resume_message(ctx, b)).await,
        "Remove-Message" => boxed(|| queue::remove_message(ctx, b)).await,
        "Get-MessageTrackingLog" => boxed(|| queue::get_message_tracking_log(ctx, b)).await,
        "Search-MessageTrackingReport" => boxed(|| tracking_report::search_cmdlet(ctx, b)).await,
        "Get-MessageTrackingReport" => boxed(|| tracking_report::get_cmdlet(ctx, b)).await,
        other => Err(Error::new(format!(
            "The cmdlet {other} is not implemented."
        ))),
    }
}
