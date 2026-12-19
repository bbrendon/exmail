//! Public folders to shared mailboxes: names, state files and the permission / address report.
//!
//! At cutover each mapped public folder subtree of the old Exchange is copied into an existing exmail (shared) mailbox
//! (`Migrator::migrate_public_folder`). What this module adds is everything around the copy that is not copied
//! automatically: the report of the folders' client permissions with the exact exmail cmdlet lines that give the same
//! access, and the SMTP addresses of a mail-enabled folder with the cmdlet line that adds them to the target mailbox. The
//! operator reviews the lines and runs them; nothing here changes the target.
//!
//! Where Exchange keeps the data: a public folder's client permissions are the ACL of the folder in the public folder
//! mailbox (`GetFolder` with `folder:PermissionSet`, `PermissionSetProperty`), its addresses are those of the
//! `MailPublicFolder` recipient (`Get-MailPublicFolder`), which `ResolveNames` lists with the mailbox type `PublicFolder`.

use crate::{
    mailbox_settings::{SrcAce, SrcTrustee},
    source::Resolved,
};
use ex_store::folder_rights as fr;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// One `--map '\Jobs=jobs@example.com'`: the public folder subtree and the shared mailbox that receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicFolderMap {
    /// Display names from the public folder root (`["Jobs"]` for `\Jobs`).
    pub path: Vec<String>,
    /// Address of the target mailbox (it must exist).
    pub target: String,
}

/// The `target` of a map that copies public folders to public folders (the public folder mailbox of exmail).
pub const PUBLIC_TARGET: &str = "public-folder-mailbox";

impl PublicFolderMap {
    /// `\CRM_Contacts` (`--pf-map`): copy this public folder with its whole subtree to the same path of exmail's public
    /// folders (the folder keeps its name and class, its subfolders stay below it, client permissions are copied).
    pub fn to_public(arg: &str) -> Result<Self, String> {
        let path = split_path(arg);
        if path.is_empty() {
            return Err(format!("--pf-map '{arg}': name a public folder below the root (copy each top-level folder)"));
        }
        Ok(Self { path, target: PUBLIC_TARGET.to_owned() })
    }

    /// The target is exmail's public folder mailbox, not a shared mailbox.
    pub fn is_public(&self) -> bool {
        self.target == PUBLIC_TARGET
    }

    /// `\Jobs=jobs@example.com` (also `Jobs/Sub=...`; the last `=` separates the target).
    pub fn parse(arg: &str) -> Result<Self, String> {
        let (p, t) = arg.rsplit_once('=').ok_or_else(|| format!("--map '{arg}': expected '\\Folder=target@example.com'"))?;
        let path = split_path(p);
        let target = t.trim().to_owned();
        if path.is_empty() {
            return Err(format!("--map '{arg}': name a public folder below the root (the whole tree cannot be mapped; map each top-level folder)"));
        }
        if !target.contains('@') {
            return Err(format!("--map '{arg}': the target must be a mailbox address"));
        }
        Ok(Self { path, target })
    }

    /// `\Jobs\Sub`.
    pub fn display(&self) -> String {
        format!("\\{}", self.path.join("\\"))
    }

    /// The prefix of the folder paths in reports and state (`Jobs/Sub`).
    pub fn prefix(&self) -> String {
        self.path.join("/")
    }

    /// Key of the mapping: the state file and the report files of one mapping never collide with another's.
    pub fn key(&self) -> String {
        let mut h = Md5::new();
        h.update(self.display().to_ascii_lowercase().as_bytes());
        h.update([0]);
        h.update(self.target.to_ascii_lowercase().as_bytes());
        let d = h.finalize();
        d[..6].iter().map(|b| format!("{b:02x}")).collect()
    }

    /// `public-folders/pf-<key>.db` below the state directory (the engine's state of this mapping).
    pub fn state_db(&self, state_dir: &Path) -> PathBuf {
        state_dir.join("public-folders").join(format!("pf-{}.db", self.key()))
    }

    /// Working directory of the mapping (exported distribution lists ...).
    pub fn work_dir(&self, state_dir: &Path) -> PathBuf {
        state_dir.join("public-folders").join(format!("pf-{}", self.key()))
    }

    /// `pf-<name>-<key>`: base name of the report files.
    pub fn report_base(&self) -> String {
        let name: String = self.path.join("_").chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' }).collect();
        format!("pf-{name}-{}", self.key())
    }
}

/// `\A\B`, `A/B`, `/A//B/` -> `["A", "B"]`.
pub fn split_path(p: &str) -> Vec<String> {
    p.split(['\\', '/']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

/// The well-known folder of the target that receives the items of a public folder of this class; `None`: a top-level folder
/// with the public folder's name.
pub fn well_known_for_class(class: &str) -> Option<(ex_store::FolderRole, &'static str)> {
    let c = class.to_ascii_lowercase();
    if c.is_empty() || c == "ipf.note" {
        Some((ex_store::FolderRole::Inbox, "Inbox"))
    } else if c == "ipf.contact" {
        Some((ex_store::FolderRole::Contacts, "Contacts"))
    } else if c == "ipf.appointment" {
        Some((ex_store::FolderRole::Calendar, "Calendar"))
    } else if c == "ipf.task" {
        Some((ex_store::FolderRole::Tasks, "Tasks"))
    } else {
        None
    }
}

/// `Reviewer`, `PublishingEditor` ... for a rights value that is exactly a role.
pub fn role_name(rights: u32) -> Option<&'static str> {
    let names = ["Owner", "PublishingEditor", "Editor", "PublishingAuthor", "Author", "NoneditingAuthor", "Reviewer", "Contributor", "None", "AvailabilityOnly", "LimitedDetails"];
    fr::ROLES.iter().position(|(_, v)| *v == rights).map(|i| names[i])
}

/// Owner, PublishingEditor or Editor: they get FullAccess to the target mailbox (they may do everything in every folder).
pub fn grants_full_access(rights: u32) -> bool {
    rights & fr::ROLE_EDITOR == fr::ROLE_EDITOR
}

/// A folder of the copy with the permissions read at the source.
#[derive(Debug, Clone)]
pub struct FolderAcl {
    /// `Jobs/Sub` (the report path).
    pub path: String,
    pub class: String,
    /// Name of the folder in the target mailbox, from the root: `Inbox`, `Contacts`, `Sub/Deeper`.
    pub target_path: String,
    /// `None`: the permissions could not be read (the reason is in `error`).
    pub acl: Option<Vec<SrcAce>>,
    pub error: Option<String>,
}

/// What the report is made of.
#[derive(Debug, Clone)]
pub struct ReportInput {
    pub map: PublicFolderMap,
    /// The mapped folder is the first entry.
    pub folders: Vec<FolderAcl>,
    /// SMTP addresses of the public folder as a mail-enabled folder (empty: none found).
    pub addresses: Vec<String>,
    /// Why no address was found, when the address book could not say.
    pub address_note: Option<String>,
}

/// The finished report: the JSON, the human-readable text and the cmdlet lines.
#[derive(Debug, Clone)]
pub struct Report {
    pub json: Value,
    pub text: String,
    pub commands: Vec<String>,
}

fn ps(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn trustee_label(t: &SrcTrustee) -> String {
    match t {
        SrcTrustee::Default => "Default".into(),
        SrcTrustee::Anonymous => "Anonymous".into(),
        SrcTrustee::Address(a) => a.clone(),
        SrcTrustee::Unknown(n) => format!("{n} (no SMTP address)"),
    }
}

fn rights_label(r: u32) -> String {
    role_name(r).map_or_else(|| format!("custom rights 0x{r:x}"), str::to_owned)
}

/// Builds the report and the cmdlet lines. Pure: no I/O.
pub fn build(input: &ReportInput) -> Report {
    let target = &input.map.target;
    let root = input.folders.first();
    let mut commands: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut reported_only: Vec<String> = Vec::new();

    // Users with full rights on the mapped folder.
    let mut full: Vec<String> = Vec::new();
    if let Some(Some(acl)) = root.map(|r| r.acl.as_ref()) {
        for ace in acl {
            if let SrcTrustee::Address(a) = &ace.trustee
                && grants_full_access(ace.rights)
                && !full.iter().any(|f| f.eq_ignore_ascii_case(a))
            {
                full.push(a.clone());
                commands.push(format!("Add-MailboxPermission -Identity {} -User {} -AccessRights FullAccess -InheritanceType All  # {} on {}", ps(target), ps(a), rights_label(ace.rights), input.map.display()));
            }
        }
    }
    let is_full = |a: &str| full.iter().any(|f| f.eq_ignore_ascii_case(a));

    for f in &input.folders {
        let Some(acl) = &f.acl else {
            notes.push(format!("{}: permissions could not be read ({}); nothing was generated for this folder", f.path, f.error.as_deref().unwrap_or("not returned")));
            continue;
        };
        let mut done: Vec<String> = Vec::new();
        for ace in acl {
            match &ace.trustee {
                SrcTrustee::Default | SrcTrustee::Anonymous | SrcTrustee::Unknown(_) => {
                    reported_only.push(format!("{}: {} has {} (reported only, not granted)", f.path, trustee_label(&ace.trustee), rights_label(ace.rights)));
                }
                SrcTrustee::Address(a) => {
                    if done.iter().any(|d| d.eq_ignore_ascii_case(a)) {
                        continue;
                    }
                    done.push(a.clone());
                    if ace.rights == fr::ROLE_NONE || ace.rights == 0 {
                        continue;
                    }
                    if is_full(a) {
                        if !grants_full_access(ace.rights) {
                            notes.push(format!("{}: {a} has only {} here but FullAccess to the mailbox (from {}) gives full rights", f.path, rights_label(ace.rights), input.map.display()));
                        }
                        continue;
                    }
                    match role_name(ace.rights) {
                        Some(role) => commands.push(format!(
                            "Add-MailboxFolderPermission -Identity {} -User {} -AccessRights {role}  # {}",
                            ps(&format!("{target}:\\{}", f.target_path.replace('/', "\\"))),
                            ps(a),
                            f.path
                        )),
                        None => commands.push(format!(
                            "# {} on {}: custom rights 0x{:x} are not a standard role; choose the closest role by hand: Add-MailboxFolderPermission -Identity {} -User {} -AccessRights <role>",
                            a,
                            f.path,
                            ace.rights,
                            ps(&format!("{target}:\\{}", f.target_path.replace('/', "\\"))),
                            ps(a)
                        )),
                    }
                }
            }
        }
    }

    // Addresses of a mail-enabled folder.
    let mut address_lines: Vec<String> = Vec::new();
    for a in &input.addresses {
        if a.eq_ignore_ascii_case(target) {
            continue;
        }
        address_lines.push(format!("Set-Mailbox -Identity {} -EmailAddresses @{{Add={}}}", ps(target), ps(&format!("smtp:{a}"))));
    }
    if input.addresses.is_empty() {
        notes.push(match &input.address_note {
            Some(n) => format!("mail-enabled addresses: {n}"),
            None => format!(
                "mail-enabled addresses: the address book lists none for {}; if the folder is mail-enabled, take its addresses from `Get-MailPublicFolder -Identity {} | fl PrimarySmtpAddress,EmailAddresses` on the old server",
                input.map.display(),
                ps(&input.map.display())
            ),
        });
    }
    commands.extend(address_lines.iter().cloned());

    let folders_json: Vec<Value> = input
        .folders
        .iter()
        .map(|f| {
            let perms: Vec<Value> = f
                .acl
                .iter()
                .flatten()
                .map(|a| json!({"user": trustee_label(&a.trustee), "kind": match &a.trustee { SrcTrustee::Default => "default", SrcTrustee::Anonymous => "anonymous", SrcTrustee::Address(_) => "user", SrcTrustee::Unknown(_) => "unknown" }, "rights": a.rights, "level": role_name(a.rights)}))
                .collect();
            json!({"path": f.path, "class": f.class, "targetFolder": format!("{target}:\\{}", f.target_path.replace('/', "\\")), "permissions": perms, "error": f.error})
        })
        .collect();
    let json = json!({
        "publicFolder": input.map.display(),
        "target": target,
        "mailEnabled": !input.addresses.is_empty(),
        "addresses": input.addresses,
        "fullAccess": full,
        "folders": folders_json,
        "reportedOnly": reported_only,
        "notes": notes,
        "commands": commands,
    });

    let mut text = String::new();
    text.push_str(&format!("Public folder {} -> shared mailbox {target}\n", input.map.display()));
    text.push_str("Review before running anything: nothing in this report has been applied.\n\n");
    text.push_str("Folders and their permissions at the source:\n");
    for f in &input.folders {
        text.push_str(&format!("  {} ({}) -> {target}:\\{}\n", f.path, if f.class.is_empty() { "IPF.Note" } else { &f.class }, f.target_path.replace('/', "\\")));
        match &f.acl {
            Some(acl) if acl.is_empty() => text.push_str("      (no entries)\n"),
            Some(acl) => {
                for a in acl {
                    text.push_str(&format!("      {:<40} {}\n", trustee_label(&a.trustee), rights_label(a.rights)));
                }
            }
            None => text.push_str(&format!("      permissions not read: {}\n", f.error.as_deref().unwrap_or("not returned"))),
        }
    }
    text.push_str(&format!("\nAddresses: {}\n", if input.addresses.is_empty() { "none found".to_owned() } else { input.addresses.join(", ") }));
    if !reported_only.is_empty() {
        text.push_str("\nReported only (not granted by any line below):\n");
        for r in &reported_only {
            text.push_str(&format!("  {r}\n"));
        }
    }
    if !notes.is_empty() {
        text.push_str("\nNotes:\n");
        for n in &notes {
            text.push_str(&format!("  {n}\n"));
        }
    }
    text.push_str("\nexmail cmdlet lines (run them with `exmail -c exmail.toml <cmdlet line>` after review):\n");
    if commands.is_empty() {
        text.push_str("  (none)\n");
    }
    for c in &commands {
        text.push_str(&format!("  {c}\n"));
    }
    Report { json, text, commands }
}

/// Writes `<base>.json`, `<base>.txt` and `<base>-commands.txt` into `dir`.
pub fn write(dir: &Path, map: &PublicFolderMap, r: &Report) -> std::io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let base = map.report_base();
    let (j, t, c) = (dir.join(format!("{base}.json")), dir.join(format!("{base}.txt")), dir.join(format!("{base}-commands.txt")));
    std::fs::write(&j, serde_json::to_string_pretty(&r.json).unwrap_or_default())?;
    std::fs::write(&t, &r.text)?;
    let mut lines = format!("# exmail cmdlet lines for {} -> {}. Review, then run each with: exmail -c exmail.toml <line>\n", map.display(), map.target);
    for l in &r.commands {
        lines.push_str(l);
        lines.push('\n');
    }
    std::fs::write(&c, lines)?;
    Ok(vec![j, t, c])
}

/// The addresses of the mail-enabled public folder `name` from `ResolveNames` answers (mailbox type `PublicFolder`).
pub fn addresses_of(name: &str, found: &[Resolved]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in found.iter().filter(|r| r.mailbox_type.eq_ignore_ascii_case("PublicFolder") && r.display_name.eq_ignore_ascii_case(name)) {
        for a in std::iter::once(&r.address).chain(r.proxies.iter()) {
            if a.contains('@') && !out.iter().any(|o| o.eq_ignore_ascii_case(a)) {
                out.push(a.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ace(a: &str, rights: u32) -> SrcAce {
        SrcAce { trustee: SrcTrustee::Address(a.into()), rights }
    }

    #[test]
    fn map_arguments() {
        let m = PublicFolderMap::parse("\\Jobs\\Sub=jobs@x.test").unwrap();
        assert_eq!(m.path, ["Jobs", "Sub"]);
        assert_eq!(m.prefix(), "Jobs/Sub");
        assert_eq!(m.display(), "\\Jobs\\Sub");
        assert!(PublicFolderMap::parse("\\=a@b.test").is_err());
        assert!(PublicFolderMap::parse("\\Jobs=nobody").is_err());
        assert!(PublicFolderMap::parse("\\Jobs").is_err());
        let a = PublicFolderMap::parse("\\Jobs=a@x.test").unwrap();
        let b = PublicFolderMap::parse("\\Jobs=b@x.test").unwrap();
        assert_ne!(a.key(), b.key());
        assert_eq!(a.key(), PublicFolderMap::parse("/jobs=A@x.test").unwrap().key());
    }

    #[test]
    fn class_mapping() {
        use ex_store::FolderRole::*;
        assert_eq!(well_known_for_class("IPF.Note").map(|x| x.0), Some(Inbox));
        assert_eq!(well_known_for_class("").map(|x| x.0), Some(Inbox));
        assert_eq!(well_known_for_class("IPF.Contact").map(|x| x.0), Some(Contacts));
        assert_eq!(well_known_for_class("ipf.appointment").map(|x| x.0), Some(Calendar));
        assert_eq!(well_known_for_class("IPF.Task").map(|x| x.0), Some(Tasks));
        assert!(well_known_for_class("IPF.StickyNote").is_none());
        assert!(well_known_for_class("IPF.Note.Custom").is_none());
    }

    #[test]
    fn roles() {
        assert_eq!(role_name(fr::ROLE_REVIEWER), Some("Reviewer"));
        assert_eq!(role_name(fr::ROLE_NONEDITING_AUTHOR), Some("NoneditingAuthor"));
        assert_eq!(role_name(0x123), None);
        assert!(grants_full_access(fr::ROLE_OWNER) && grants_full_access(fr::ROLE_PUBLISHING_EDITOR) && grants_full_access(fr::ROLE_EDITOR));
        assert!(!grants_full_access(fr::ROLE_PUBLISHING_AUTHOR) && !grants_full_access(fr::ROLE_AUTHOR) && !grants_full_access(fr::ROLE_REVIEWER));
    }

    #[test]
    fn report_lines() {
        let map = PublicFolderMap::parse("\\Jobs=jobs@new.test").unwrap();
        let input = ReportInput {
            map,
            folders: vec![
                FolderAcl {
                    path: "Jobs".into(),
                    class: "IPF.Note".into(),
                    target_path: "Inbox".into(),
                    acl: Some(vec![
                        ace("boss@old.test", fr::ROLE_OWNER),
                        ace("ed@old.test", fr::ROLE_EDITOR),
                        ace("rev@old.test", fr::ROLE_REVIEWER),
                        SrcAce { trustee: SrcTrustee::Default, rights: fr::ROLE_AUTHOR },
                        SrcAce { trustee: SrcTrustee::Anonymous, rights: fr::ROLE_NONE },
                        SrcAce { trustee: SrcTrustee::Unknown("Old Group".into()), rights: fr::ROLE_EDITOR },
                    ]),
                    error: None,
                },
                FolderAcl {
                    path: "Jobs/Sub's".into(),
                    class: "IPF.Note".into(),
                    target_path: "Sub's".into(),
                    acl: Some(vec![ace("rev@old.test", fr::ROLE_AUTHOR), ace("ed@old.test", fr::ROLE_REVIEWER), ace("odd@old.test", 0x123)]),
                    error: None,
                },
                FolderAcl { path: "Jobs/Locked".into(), class: "IPF.Note".into(), target_path: "Locked".into(), acl: None, error: Some("ErrorAccessDenied".into()) },
            ],
            addresses: vec!["jobs@old.test".into(), "jobs-alias@old.test".into()],
            address_note: None,
        };
        let r = build(&input);
        let c = &r.commands;
        assert!(c.iter().any(|l| l.starts_with("Add-MailboxPermission -Identity 'jobs@new.test' -User 'boss@old.test' -AccessRights FullAccess")));
        assert!(c.iter().any(|l| l.starts_with("Add-MailboxPermission -Identity 'jobs@new.test' -User 'ed@old.test' -AccessRights FullAccess")));
        assert!(c.iter().any(|l| l.starts_with("Add-MailboxFolderPermission -Identity 'jobs@new.test:\\Inbox' -User 'rev@old.test' -AccessRights Reviewer")));
        assert!(c.iter().any(|l| l.starts_with("Add-MailboxFolderPermission -Identity 'jobs@new.test:\\Sub''s' -User 'rev@old.test' -AccessRights Author")));
        // A FullAccess user needs no folder line; a user with a custom right gets a comment, not a command.
        assert!(!c.iter().any(|l| l.starts_with("Add-MailboxFolderPermission") && l.contains("'ed@old.test'")));
        assert!(c.iter().any(|l| l.starts_with('#') && l.contains("odd@old.test") && l.contains("0x123")));
        assert!(c.iter().any(|l| l == "Set-Mailbox -Identity 'jobs@new.test' -EmailAddresses @{Add='smtp:jobs@old.test'}"));
        assert!(c.iter().any(|l| l.contains("smtp:jobs-alias@old.test")));
        // Default / Anonymous / unnamed entries are reported only.
        assert!(!c.iter().any(|l| l.contains("Default") || l.contains("Anonymous") || l.contains("Old Group")));
        let only = r.json["reportedOnly"].as_array().unwrap();
        assert_eq!(only.len(), 3);
        let notes = r.json["notes"].to_string();
        assert!(notes.contains("Jobs/Locked") && notes.contains("FullAccess to the mailbox"));
        assert!(r.text.contains("Reviewer") && r.text.contains("nothing in this report has been applied"));
        assert_eq!(r.json["fullAccess"].as_array().unwrap().len(), 2);
        assert_eq!(r.json["mailEnabled"], true);
    }

    #[test]
    fn no_address_found_points_at_get_mailpublicfolder() {
        let input = ReportInput { map: PublicFolderMap::parse("\\Receipts=r@new.test").unwrap(), folders: vec![], addresses: vec![], address_note: None };
        let r = build(&input);
        assert!(r.json["notes"].to_string().contains("Get-MailPublicFolder"));
        assert_eq!(r.json["mailEnabled"], false);
        assert!(r.commands.is_empty());
    }

    #[test]
    fn addresses_from_the_address_book() {
        let mk = |t: &str, n: &str, a: &str, p: &[&str]| Resolved {
            display_name: n.into(),
            address: a.into(),
            routing_type: "SMTP".into(),
            mailbox_type: t.into(),
            proxies: p.iter().map(|s| (*s).to_owned()).collect(),
            x500: vec![],
        };
        let found = vec![mk("Mailbox", "Jobs", "person@old.test", &[]), mk("PublicFolder", "Jobs", "jobs@old.test", &["jobs@old.test", "j2@old.test"]), mk("PublicFolder", "Jobs2", "x@old.test", &[])];
        assert_eq!(addresses_of("jobs", &found), ["jobs@old.test", "j2@old.test"]);
    }
}
