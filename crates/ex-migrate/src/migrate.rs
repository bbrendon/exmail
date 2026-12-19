//! The migration engine: copies one source mailbox (via EWS) into an exmail account (via `ex-store`).
//!
//! A pass is idempotent. Folder hierarchy and per-folder item syncs are driven by persisted EWS sync states;
//! `state.db` maps source ids to target ids, so later passes only copy what changed and propagate deletions.

use crate::{
    convert::{self, ConvertCtx, FlagStatus, MailData},
    source::{ChangeKind, Group, ItemChange, Source, SrcFolder, group_of},
    publicfolders::{self, PublicFolderMap},
    state::{FolderRow, ItemRow, Problem, State},
};
use anyhow::{Context, Result, anyhow};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chrono::{DateTime, Utc};
use ex_pim::{CalendarItem, Contact, Note, Oof, Task};
use crate::progress::Progress;
use ex_store::{Account, Durability, Flags, FolderRole, NamedPropKey, NewItem, PropBlob, Store};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Debug, Clone)]
pub struct Options {
    /// Count only: no writes to the target or the state directory.
    pub dry_run: bool,
    /// Folder paths (`Inbox/Old`) not to copy, with their subfolders.
    pub exclude_folders: Vec<String>,
    /// Do not copy OOF, categories; do not import or export inbox rules and distribution lists.
    pub skip_settings: bool,
    /// Messages and items larger than this are skipped (reported).
    pub max_item_bytes: u64,
    /// `MaxChangesReturned` of `SyncFolderItems`.
    pub sync_batch: u32,
    /// Items per `GetItem` request, and the size budget of one request.
    pub fetch_items: usize,
    pub fetch_bytes: u64,
    pub state_dir: PathBuf,
    /// Only add alias addresses whose domain is one of these (empty: all).
    pub alias_domains: Vec<String>,
    pub quiet: bool,
    /// Set (by the signal handler) to stop at the next item boundary.
    pub cancel: Arc<AtomicBool>,
    /// Progress display (stderr); the default shows nothing.
    pub progress: Progress,
    /// Durability the target store was opened with (recorded in the state, see `previous_run_may_be_ahead`).
    pub durability: Durability,
    /// The time zone (Windows id) of the mailbox owner, for all-day items whose source names none. Default: the
    /// `timezone` option of the source mailbox (`OWA.UserOptions`).
    pub calendar_time_zone: Option<String>,
    /// Write calendar items the way versions before conversion revisions did (no zone normalisation, no check of the
    /// start time) and record no revision. Exists to build the state that a repair run starts from; not a CLI option.
    #[doc(hidden)]
    pub legacy_calendar_conversion: bool,
    /// Also copy the In-Place Archive, when the mailbox has one, into the folder [`ARCHIVE_FOLDER`] of the main mailbox.
    pub archive: bool,
    /// Public folder runs: where the permission / address reports are written (default: `<state_dir>/public-folders`).
    pub report_dir: Option<PathBuf>,
    /// Public folder runs: do not read the permissions and write no report.
    pub skip_permission_report: bool,
    /// Adoption (see [`Migrator::adopt_mailbox`]): replace a state that exists (it is moved aside) instead of refusing.
    pub force: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            dry_run: false,
            exclude_folders: Vec::new(),
            skip_settings: false,
            max_item_bytes: 150 * 1024 * 1024,
            sync_batch: 100,
            fetch_items: 25,
            fetch_bytes: 24 * 1024 * 1024,
            state_dir: PathBuf::from("migrate-state"),
            alias_domains: Vec::new(),
            quiet: false,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Progress::default(),
            durability: Durability::Full,
            calendar_time_zone: None,
            legacy_calendar_conversion: false,
            archive: true,
            report_dir: None,
            skip_permission_report: false,
            force: false,
        }
    }
}

/// Top-level folder of the target mailbox that holds the copy of the source's In-Place Archive.
pub const ARCHIVE_FOLDER: &str = "Online Archive";

/// State database of the archive copy, next to `state.db` of the primary (distinct keys: the two never share rows).
pub const ARCHIVE_STATE_DB: &str = "archive.db";

/// One mailbox to migrate.
#[derive(Debug, Clone, Default)]
pub struct MailboxSpec {
    pub source: String,
    pub target: String,
    pub display_name: Option<String>,
    pub aliases: Vec<String>,
    /// Plain password for a new account (never logged).
    pub password: Option<String>,
    /// Per-user credentials for the source (instead of impersonation).
    pub source_user: Option<String>,
    pub source_password: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct FolderReport {
    pub path: String,
    pub created: u64,
    pub updated: u64,
    pub deleted: u64,
    pub skipped: u64,
    pub errors: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub source: String,
    pub target: String,
    pub dry_run: bool,
    pub account_created: bool,
    pub folders_created: u64,
    pub folders_total: u64,
    pub folders: Vec<FolderReport>,
    /// Skipped items by reason.
    pub skipped: BTreeMap<String, u64>,
    pub errors: Vec<String>,
    /// Stopped early by SIGINT/SIGTERM at an item boundary; a new run continues.
    pub interrupted: bool,
    pub warnings: Vec<String>,
    /// Settings handled (`oof`, `categories`, ...).
    pub settings: Vec<String>,
    /// Items that could not be copied and are still recorded as failed when the run ends (a new run retries them).
    pub failed_items: u64,
    /// Folders left out on purpose: (path, reason).
    pub skipped_folders: Vec<(String, String)>,
    /// Calendar items written by an older version and looked at again in this run.
    pub calendar_repair: CalendarRepair,
    /// Messages written by an older version (as `IPM.Note`) that got the class the source has: reports, meeting messages, posts ...
    pub class_repaired: u64,
    /// Distribution lists an older version only exported to `distribution-lists.json` that were written as items.
    pub distlists_repaired: u64,
    /// The mailbox has an In-Place Archive (copied, or in a dry run counted, below `Online Archive`).
    pub archive_found: bool,
}

/// What the repair of calendar items written by an older conversion revision did (see [`convert::CALENDAR_REV`]).
#[derive(Debug, Clone, Default)]
pub struct CalendarRepair {
    /// Items rewritten because the new conversion differs.
    pub repaired: u64,
    /// Items the new conversion gives the same result for (nothing written).
    pub unchanged: u64,
    /// Items changed on the target since they were imported: not touched. `"subject" (start)`.
    pub changed_on_target: Vec<String>,
    /// Items that the source can no longer provide in a usable form, or that cannot be read: left as they are.
    pub not_repaired: Vec<String>,
    /// Items deleted on the target by the user: not copied again.
    pub deleted_on_target: u64,
}

impl CalendarRepair {
    fn touched(&self) -> bool {
        self.repaired + self.unchanged + self.deleted_on_target > 0 || !self.changed_on_target.is_empty() || !self.not_repaired.is_empty()
    }
}

impl Report {
    pub fn totals(&self) -> FolderReport {
        let mut t = FolderReport { path: "total".into(), ..Default::default() };
        for f in &self.folders {
            t.created += f.created;
            t.updated += f.updated;
            t.deleted += f.deleted;
            t.skipped += f.skipped;
            t.errors += f.errors;
            t.bytes += f.bytes;
        }
        t
    }

    pub fn ok(&self) -> bool {
        self.errors.is_empty() && !self.interrupted
    }

    pub fn print(&self) {
        let t = self.totals();
        let verb = if self.dry_run { "would copy" } else { "copied" };
        println!("== {} -> {}{}", self.source, self.target, if self.dry_run { " (dry run)" } else { "" });
        println!(
            "   folders: {} mapped, {} {}; items: {} new, {} updated, {} deleted; {:.1} MiB {}",
            self.folders_total,
            self.folders_created,
            if self.dry_run { "to create" } else { "created" },
            t.created,
            t.updated,
            t.deleted,
            t.bytes as f64 / 1048576.0,
            verb
        );
        if self.archive_found {
            let pre = format!("{ARCHIVE_FOLDER}/");
            let mut t = FolderReport::default();
            let mut n = 0;
            for f in self.folders.iter().filter(|f| f.path.starts_with(&pre)) {
                n += 1;
                t.created += f.created;
                t.updated += f.updated;
                t.deleted += f.deleted;
                t.bytes += f.bytes;
            }
            println!(
                "   In-Place Archive (into \"{ARCHIVE_FOLDER}\"): {n} folder(s); items: {} new, {} updated, {} deleted; {:.1} MiB {}",
                t.created,
                t.updated,
                t.deleted,
                t.bytes as f64 / 1048576.0,
                if self.dry_run { "would copy" } else { "copied" }
            );
        }
        if self.account_created {
            println!("   account {}: {}", self.target, if self.dry_run { "would be created" } else { "created" });
        }
        for (reason, n) in &self.skipped {
            println!("   skipped {n} item(s): {reason}");
        }
        if !self.skipped_folders.is_empty() {
            println!("   folders not copied on purpose: {}", describe_skipped(&self.skipped_folders));
        }
        if self.failed_items > 0 {
            println!(
                "   items: {} copied, {} failed; the failed ones are listed below, and running the same command again retries them",
                t.created + t.updated,
                self.failed_items
            );
        }
        let r = &self.calendar_repair;
        if r.touched() {
            println!(
                "   calendar repair: {} item(s) written by an older version were repaired, {} needed no change, {} changed on the new server since the import and were left alone, {} deleted there and not copied again, {} could not be repaired",
                r.repaired,
                r.unchanged,
                r.changed_on_target.len(),
                r.deleted_on_target,
                r.not_repaired.len()
            );
            for c in &r.changed_on_target {
                println!("   left alone (changed on the new server): {c}");
            }
            for c in &r.not_repaired {
                println!("   not repaired: {c}");
            }
        }
        if self.class_repaired > 0 {
            println!("   repair: {} message(s) written by an older version as plain notes got the message class of the source", self.class_repaired);
        }
        if self.distlists_repaired > 0 {
            println!("   repair: {} distribution list(s) written by an older version only to distribution-lists.json were written as items", self.distlists_repaired);
        }
        for s in &self.settings {
            println!("   settings: {s}");
        }
        for w in &self.warnings {
            println!("   warning: {w}");
        }
        for e in &self.errors {
            println!("   ERROR: {e}");
        }
        if self.interrupted {
            println!("   INTERRUPTED: stopped at an item boundary, what was copied is kept; run the same command again to continue");
        }
        println!("   result: {}", if self.interrupted { "interrupted" } else if self.ok() { "ok" } else { "completed with errors" });
    }
}

/// `path (reason), path (reason)` for the one-line list of folders left out.
pub fn describe_skipped(list: &[(String, String)]) -> String {
    list.iter().map(|(p, r)| format!("{p} ({r})")).collect::<Vec<_>>().join(", ")
}

mod adopt;
pub use adopt::{AdoptFolder, AdoptReport};

pub struct Migrator {
    /// `None` in dry runs without a target data directory.
    pub store: Option<Store>,
    pub opts: Options,
}

/// Directory holding one mailbox's state files.
pub fn mailbox_dir(state_dir: &Path, source: &str) -> PathBuf {
    let name: String = source.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '-' | '_') { c } else { '_' }).collect();
    state_dir.join(name)
}

fn role_of_distinguished(name: &str) -> Option<FolderRole> {
    Some(match name {
        "inbox" => FolderRole::Inbox,
        "drafts" => FolderRole::Drafts,
        "sentitems" => FolderRole::SentItems,
        "deleteditems" => FolderRole::DeletedItems,
        "junkemail" => FolderRole::JunkEmail,
        "outbox" => FolderRole::Outbox,
        "calendar" => FolderRole::Calendar,
        "contacts" => FolderRole::Contacts,
        "tasks" => FolderRole::Tasks,
        "notes" => FolderRole::Notes,
        "journal" => FolderRole::Journal,
        _ => return None,
    })
}

/// Top-level folders of the message store that clients do not show and nobody wants migrated.
const SYSTEM_FOLDER_NAMES: &[&str] = &[
    "conversation action settings", "quick step settings", "yammer root", "yammer inbound", "yammer outbound", "yammer feeds", "social activity notifications",
    "externalcontacts", "peoplecentricconversation buddies", "sync issues", "conflicts", "local failures", "server failures", "recipient cache", "gal contacts",
];

/// Why a folder is not migrated (`None`: migrate it).
pub fn skip_reason(f: &SrcFolder, path: &str, system_ids: &HashSet<String>, exclude: &[String]) -> Option<String> {
    if system_ids.contains(&f.id) {
        return Some("system folder".into());
    }
    if f.hidden {
        return Some("hidden folder".into());
    }
    // A saved search holds no items of its own: copying its contents would duplicate items that are in other folders.
    if f.search {
        return Some("search folder (its items live in other folders; the saved search itself is not recreated)".into());
    }
    let class = f.class.to_ascii_lowercase();
    let junk_class = class.starts_with("ipf.configuration")
        || class.starts_with("ipf.storeitem")
        || class.starts_with("ipf.note.microsoft.conversation")
        || class.starts_with("ipf.contact.")
        || class.starts_with("ipf.shortcutfolder")
        || class.starts_with("ipf.task.");
    if junk_class {
        return Some(format!("system folder class {}", f.class));
    }
    if !path.contains('/') && SYSTEM_FOLDER_NAMES.contains(&f.name.to_ascii_lowercase().as_str()) {
        return Some("system folder".into());
    }
    let p = path.to_ascii_lowercase();
    for e in exclude {
        let e = e.trim_matches('/').to_ascii_lowercase();
        if p == e || p.starts_with(&format!("{e}/")) {
            return Some("excluded by --exclude-folder".into());
        }
    }
    None
}

/// Splits changes into batches of at most `max_items` items and about `max_bytes` bytes (an oversized single
/// item gets a batch of its own).
pub fn chunk<'a>(changes: &[&'a ItemChange], max_items: usize, max_bytes: u64) -> Vec<Vec<&'a ItemChange>> {
    let mut out: Vec<Vec<&ItemChange>> = Vec::new();
    let mut bytes = 0u64;
    for c in changes {
        let size = c.size.max(0) as u64;
        match out.last_mut() {
            Some(cur) if cur.len() < max_items && bytes + size <= max_bytes => {
                cur.push(c);
                bytes += size;
            }
            _ => {
                out.push(vec![c]);
                bytes = size;
            }
        }
    }
    out
}

fn message_id_of(raw: &[u8]) -> Option<String> {
    let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").or_else(|| raw.windows(2).position(|w| w == b"\n\n")).unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..head_end.min(raw.len())]);
    let mut lines = head.lines().peekable();
    while let Some(l) = lines.next() {
        if l.get(..11).is_some_and(|p| p.eq_ignore_ascii_case("message-id:")) {
            let mut v = l[11..].to_owned();
            while lines.peek().is_some_and(|n| n.starts_with(' ') || n.starts_with('\t')) {
                v.push_str(lines.next().unwrap_or_default().trim());
            }
            let v = v.trim().trim_start_matches('<').trim_end_matches('>').trim().to_owned();
            return (!v.is_empty()).then_some(v);
        }
    }
    None
}

impl Migrator {
    pub fn new(store: Option<Store>, opts: Options) -> Self {
        Self { store, opts }
    }

    /// Migrates one mailbox; never panics, problems end up in the report.
    pub async fn migrate_mailbox(&self, src: &Source, mb: &MailboxSpec) -> Report {
        let mut rep = Report { source: mb.source.clone(), target: mb.target.clone(), dry_run: self.opts.dry_run, ..Default::default() };
        self.opts.progress.begin_mailbox(&mb.source);
        if let Err(e) = self.run(src, mb, &mut rep).await {
            let hint = e.downcast_ref::<crate::ews::EwsError>().and_then(|e| e.hint()).map(|h| format!(" ({h})")).unwrap_or_default();
            rep.errors.push(format!("{e:#}{hint}"));
        }
        self.opts.progress.end_mailbox();
        rep
    }

    fn say(&self, msg: impl AsRef<str>) {
        if !self.opts.quiet {
            self.opts.progress.line(msg.as_ref());
        }
    }

    async fn run(&self, src: &Source, mb: &MailboxSpec, rep: &mut Report) -> Result<()> {
        let dir = mailbox_dir(&self.opts.state_dir, &mb.source);
        let state = if self.opts.dry_run {
            State::open(None).await?
        } else {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            State::open(Some(&dir.join("state.db"))).await?
        };
        state.set_meta("source", &mb.source).await?;
        let unclean = if self.opts.dry_run { false } else { self.previous_run_may_be_ahead(&state).await? };
        state.set_meta("target", &mb.target).await?;

        // Reach the source before touching the target: wrong credentials or a missing mailbox must not leave an account behind.
        self.opts.progress.phase(&format!("connecting to the source and signing in ({})", mb.source));
        let dist = src.distinguished_folders().await.context("reading the distinguished folders")?;

        self.opts.progress.phase("looking the mailbox up in the address book");
        // Who is this mailbox (display name, proxy addresses)?
        let mut aliases: Vec<String> = mb.aliases.clone();
        let mut display = mb.display_name.clone();
        let mut x500: Vec<String> = Vec::new();
        match src.resolve(&mb.source).await {
            Ok(list) => {
                if let Some(r) = list.iter().find(|r| r.address.eq_ignore_ascii_case(&mb.source) || r.proxies.iter().any(|p| p.eq_ignore_ascii_case(&mb.source))) {
                    if display.is_none() && !r.display_name.is_empty() {
                        display = Some(r.display_name.clone());
                    }
                    aliases.extend(r.proxies.iter().cloned());
                    x500.extend(r.x500.iter().cloned());
                    if !r.address.is_empty() {
                        aliases.push(r.address.clone());
                    }
                }
            }
            Err(e) => rep.warnings.push(format!("could not resolve {} in the address book ({e}); using the CSV data only", mb.source)),
        }
        aliases.retain(|a| a.contains('@') && !a.eq_ignore_ascii_case(&mb.target));
        if !self.opts.alias_domains.is_empty() {
            aliases.retain(|a| a.rsplit('@').next().is_some_and(|d| self.opts.alias_domains.iter().any(|x| x.eq_ignore_ascii_case(d))));
        }
        let mut seen = HashSet::new();
        aliases.retain(|a| seen.insert(a.to_ascii_lowercase()));

        self.opts.progress.phase("preparing the target account");
        let acct = self.ensure_account(mb, display.as_deref(), &aliases, rep).await?;
        let own_addresses: Vec<String> = std::iter::once(mb.source.to_ascii_lowercase()).chain(aliases.iter().map(|a| a.to_ascii_lowercase())).collect();
        let primary_root = dist.iter().find(|(n, _)| n == "msgfolderroot").map(|(_, f)| f.id.clone());
        {
            let mut run = Run {
                m: self,
                src,
                mb,
                state,
                dir: dir.clone(),
                dist,
                acct: acct.clone(),
                ctx: ConvertCtx { own_addresses: own_addresses.clone(), ..Default::default() },
                rep: &mut *rep,
                totals: HashMap::new(),
                verify_state: unclean,
                extra_removed: 0,
                ambiguous: HashSet::new(),
                skipped_folders: BTreeMap::new(),
                mailbox_zone: None,
                own_dns: x500,
                archive: false,
                archive_root: None,
                exclude: self.opts.exclude_folders.clone(),
                dl_file: "distribution-lists.json",
                public: false,
                path_prefix: String::new(),
            };
            run.m.opts.progress.phase("reading the folder hierarchy");
            run.sync_folders().await?;
            if !run.stopped() {
                run.sync_all_items().await?;
            }
            if !self.opts.skip_settings && !run.stopped() {
                run.settings().await;
            }
            if !self.opts.dry_run {
                run.keep_legacy_dns().await;
                // Recorded last: a run that did not get here ended abnormally (see `previous_run_may_be_ahead`).
                run.state.set_meta("run_end", &unix_now().to_string()).await?;
                run.state.set_meta("run_open", "0").await?;
            }
        }
        if self.opts.archive && !rep.interrupted && !self.opts.cancel.load(Ordering::Relaxed) {
            self.run_archive(src, mb, rep, &dir, acct, own_addresses, primary_root.as_deref().unwrap_or_default()).await?;
        }
        Ok(())
    }

    /// Copies the In-Place Archive of the source into `Online Archive` of the target mailbox: the same machinery as the
    /// primary copy with its own state database (`archive.db`), the hierarchy read below `archivemsgfolderroot`, and the
    /// archive's top-level folders created below the target folder `Online Archive` (never merged into well-known folders).
    #[allow(clippy::too_many_arguments)]
    async fn run_archive(&self, src: &Source, mb: &MailboxSpec, rep: &mut Report, dir: &Path, acct: Option<Account>, own_addresses: Vec<String>, primary_root: &str) -> Result<()> {
        self.opts.progress.phase("looking for the In-Place Archive");
        let asrc = src.archive_view();
        let root = match asrc.archive_root(primary_root).await {
            Ok(Some(r)) => r,
            Ok(None) => {
                self.say(format!("{}: no In-Place Archive, nothing more to copy", mb.source));
                return Ok(());
            }
            Err(e) => {
                let hint = e.hint().map(|h| format!(" ({h})")).unwrap_or_default();
                rep.errors.push(format!("In-Place Archive: {e}{hint}"));
                return Ok(());
            }
        };
        rep.archive_found = true;
        self.say(format!("{}: In-Place Archive found; copying it into the folder \"{ARCHIVE_FOLDER}\"", mb.source));
        let state = if self.opts.dry_run { State::open(None).await? } else { State::open(Some(&dir.join(ARCHIVE_STATE_DB))).await? };
        state.set_meta("source", &mb.source).await?;
        let unclean = if self.opts.dry_run { false } else { self.previous_run_may_be_ahead(&state).await? };
        state.set_meta("target", &mb.target).await?;
        let archive_root = match (&self.store, &acct) {
            (Some(store), Some(a)) if !self.opts.dry_run => Some(ensure_archive_folder(store, a.id).await?),
            _ => None,
        };
        // `--exclude-folder "Online Archive/Old"` leaves `Old` of the archive out.
        let prefix = format!("{}/", ARCHIVE_FOLDER.to_ascii_lowercase());
        let exclude: Vec<String> = self.opts.exclude_folders.iter().map(|e| e.trim_matches('/')).filter(|e| e.to_ascii_lowercase().starts_with(&prefix)).map(|e| e[prefix.len()..].to_owned()).collect();
        let mut arep = Report { source: mb.source.clone(), target: mb.target.clone(), dry_run: self.opts.dry_run, ..Default::default() };
        let res = {
            let mut run = Run {
                m: self,
                src: &asrc,
                mb,
                state,
                dir: dir.to_path_buf(),
                dist: vec![("msgfolderroot".to_owned(), root)],
                acct,
                ctx: ConvertCtx { own_addresses, ..Default::default() },
                rep: &mut arep,
                totals: HashMap::new(),
                verify_state: unclean,
                extra_removed: 0,
                ambiguous: HashSet::new(),
                skipped_folders: BTreeMap::new(),
                mailbox_zone: None,
                own_dns: Vec::new(),
                archive: true,
                archive_root,
                exclude,
                dl_file: "distribution-lists-archive.json",
                public: false,
                path_prefix: String::new(),
            };
            run.m.opts.progress.phase("reading the folder hierarchy of the In-Place Archive");
            let mut res = run.sync_folders().await;
            if res.is_ok() && !run.stopped() {
                res = run.sync_all_items().await;
            }
            if res.is_ok() && !self.opts.dry_run {
                run.state.set_meta("run_end", &unix_now().to_string()).await?;
                run.state.set_meta("run_open", "0").await?;
            }
            res
        };
        // Fold the archive's numbers into the report: its folders are listed as `Online Archive/<path>`.
        let pre = |p: &str| format!("{ARCHIVE_FOLDER}/{p}");
        rep.folders_created += arep.folders_created;
        rep.folders_total += arep.folders_total;
        rep.folders.extend(arep.folders.into_iter().map(|mut f| {
            f.path = pre(&f.path);
            f
        }));
        for (reason, n) in arep.skipped {
            *rep.skipped.entry(reason).or_default() += n;
        }
        rep.skipped_folders.extend(arep.skipped_folders.into_iter().map(|(p, w)| (pre(&p), w)));
        rep.errors.extend(arep.errors.into_iter().map(|e| format!("In-Place Archive: {e}")));
        rep.warnings.extend(arep.warnings.into_iter().map(|e| format!("In-Place Archive: {e}")));
        rep.failed_items += arep.failed_items;
        rep.interrupted |= arep.interrupted;
        rep.class_repaired += arep.class_repaired;
        if let Err(e) = res {
            rep.errors.push(format!("In-Place Archive: {e:#}"));
        }
        Ok(())
    }

    /// Copies the public folder subtree `map.path` of the source into the existing (shared) mailbox `map.target`: the same
    /// machinery as the primary copy with a state database of its own (`public-folders/pf-<key>.db`, so ids of different
    /// mappings and of the mailbox copies never meet), the hierarchy read below `publicfoldersroot`. The subfolders of the
    /// mapped folder become top-level folders of the target, its own items go to the well-known folder of its class
    /// (`publicfolders::well_known_for_class`). Afterwards the folders' permissions and the folder's addresses are written
    /// to a report with the cmdlet lines to apply them by hand; nothing of that is applied.
    pub async fn migrate_public_folder(&self, src: &Source, map: &PublicFolderMap) -> Report {
        let mut rep = Report { source: map.display(), target: map.target.clone(), dry_run: self.opts.dry_run, ..Default::default() };
        self.opts.progress.begin_mailbox(&map.display());
        if let Err(e) = self.run_public_folder(src, map, &mut rep).await {
            let hint = e.downcast_ref::<crate::ews::EwsError>().and_then(|e| e.hint()).map(|h| format!(" ({h})")).unwrap_or_default();
            rep.errors.push(format!("{e:#}{hint}"));
        }
        self.opts.progress.end_mailbox();
        rep
    }

    async fn run_public_folder(&self, src: &Source, map: &PublicFolderMap, rep: &mut Report) -> Result<()> {
        let psrc = src.public_view();
        self.opts.progress.phase(&format!("looking for the public folder {}", map.display()));
        let root = psrc
            .find_public_folder(&map.path)
            .await
            .context("reading the public folder hierarchy")?
            .ok_or_else(|| anyhow!("public folder {} not found (folder names are matched from the public folder root, case-insensitive)", map.display()))?;
        // The target is never created here: a shared mailbox has to exist (New-Mailbox -Shared), with the right type and addresses.
        let acct = match &self.store {
            // Public folders to public folders: the target is exmail's public folder mailbox (New-Mailbox -PublicFolder).
            Some(store) if map.is_public() => match store.public_account_id().await? {
                Some(id) => Some(store.account(id).await?),
                None if self.opts.dry_run => {
                    rep.warnings.push("exmail has no public folder mailbox yet: create it first (New-Mailbox -PublicFolder)".into());
                    None
                }
                None => return Err(anyhow!("exmail has no public folder mailbox: create it first (New-Mailbox -PublicFolder -Name pub1), then run again")),
            },
            Some(store) => match store.account_by_address(&map.target).await? {
                Some(a) => Some(a),
                None if self.opts.dry_run => {
                    rep.warnings.push(format!("target mailbox {} does not exist yet: create it first (New-Mailbox -Shared)", map.target));
                    None
                }
                None => return Err(anyhow!("target mailbox {} does not exist: create the shared mailbox first (New-Mailbox -Shared ...), then run again", map.target)),
            },
            None => None,
        };
        let state = if self.opts.dry_run {
            State::open(None).await?
        } else {
            let (db, dir) = (map.state_db(&self.opts.state_dir), map.work_dir(&self.opts.state_dir));
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            State::open(Some(&db)).await?
        };
        state.set_meta("source", &map.display()).await?;
        state.set_meta("target", &map.target).await?;
        let unclean = if self.opts.dry_run { false } else { self.previous_run_may_be_ahead(&state).await? };
        if map.is_public() {
            self.say(format!("{} -> the public folders of exmail (same path, subfolders and permissions kept)", map.display()));
        } else {
            self.say(format!("{} -> {}: its subfolders are copied as top-level folders of the target mailbox", map.display(), map.target));
        }
        {
            let mut run = Run {
                m: self,
                src: &psrc,
                mb: &MailboxSpec { source: map.display(), target: map.target.clone(), ..Default::default() },
                state,
                dir: map.work_dir(&self.opts.state_dir),
                dist: vec![("msgfolderroot".to_owned(), root.clone())],
                acct,
                ctx: ConvertCtx { own_addresses: vec![map.target.to_ascii_lowercase()], ..Default::default() },
                rep: &mut *rep,
                totals: HashMap::new(),
                verify_state: unclean,
                extra_removed: 0,
                ambiguous: HashSet::new(),
                skipped_folders: BTreeMap::new(),
                mailbox_zone: None,
                own_dns: Vec::new(),
                archive: false,
                archive_root: None,
                exclude: self.opts.exclude_folders.clone(),
                dl_file: "distribution-lists.json",
                public: true,
                path_prefix: map.prefix(),
            };
            run.m.opts.progress.phase("reading the folder hierarchy of the public folder tree");
            let mut res = run.map_public_root(&root, map.is_public()).await;
            if res.is_ok() {
                res = run.sync_folders().await;
            }
            if res.is_ok() && !run.stopped() {
                res = run.sync_all_items().await;
            }
            if res.is_ok() && !run.stopped() && map.is_public() && !self.opts.skip_permission_report {
                // Client permissions, mapped by SMTP address.
                run.copy_permissions().await;
            }
            if res.is_ok() && !run.stopped() && !self.opts.skip_permission_report && !map.is_public() {
                run.public_folder_report(map, &root).await;
            }
            if res.is_ok() && !self.opts.dry_run {
                run.state.set_meta("run_end", &unix_now().to_string()).await?;
                run.state.set_meta("run_open", "0").await?;
            }
            res
        }
    }

    async fn ensure_account(&self, mb: &MailboxSpec, display: Option<&str>, aliases: &[String], rep: &mut Report) -> Result<Option<Account>> {
        let Some(store) = &self.store else {
            rep.account_created = true;
            return Ok(None);
        };
        let existing = store.account_by_address(&mb.target).await?;
        let acct = match existing {
            Some(a) => a,
            None => {
                rep.account_created = true;
                if self.opts.dry_run {
                    return Ok(None);
                }
                let name = display.map(str::to_owned).unwrap_or_else(|| mb.target.split('@').next().unwrap_or_default().to_owned());
                let hash = mb.password.as_deref().map(ex_auth::hash_password);
                let created = store.create_account(&mb.target, &name, hash.as_deref()).await?;
                if let Some(p) = &mb.password {
                    store.set_nt_hash(created.id, &ex_auth::nt_hash(p)).await?;
                }
                created
            }
        };
        if !self.opts.dry_run {
            if acct.password_hash.is_none()
                && !rep.account_created
                && let Some(p) = &mb.password
            {
                ex_auth::set_password(store, acct.id, p).await?;
            }
            for a in aliases {
                match store.account_by_address(a).await? {
                    Some(o) if o.id == acct.id => {}
                    Some(o) => rep.warnings.push(format!("alias {a} not added: it already belongs to {}", o.primary_address)),
                    None => store.add_address(acct.id, a).await?,
                }
            }
        }
        Ok(Some(acct))
    }
}

/// The folder `Online Archive` below the message root of the target mailbox (found by name, so a re-run reuses it).
async fn ensure_archive_folder(store: &Store, aid: i64) -> Result<i64> {
    let root = store.folder_by_role(aid, FolderRole::MsgFolderRoot).await?.id;
    let find = |all: Vec<ex_store::Folder>| all.into_iter().find(|x| x.parent_id == Some(root) && x.display_name.eq_ignore_ascii_case(ARCHIVE_FOLDER));
    if let Some(f) = find(store.folders_all(aid).await?) {
        return Ok(f.id);
    }
    match store.create_folder(aid, root, ARCHIVE_FOLDER, "IPF.Note").await {
        Ok(f) => Ok(f.id),
        Err(ex_store::Error::Conflict(_)) => find(store.folders_all(aid).await?).map(|f| f.id).ok_or_else(|| anyhow!("cannot create folder {ARCHIVE_FOLDER}")),
        Err(e) => Err(e.into()),
    }
}

struct Run<'a> {
    m: &'a Migrator,
    src: &'a Source,
    mb: &'a MailboxSpec,
    state: State,
    dir: PathBuf,
    dist: Vec<(String, SrcFolder)>,
    acct: Option<Account>,
    ctx: ConvertCtx,
    rep: &'a mut Report,
    /// `TotalCount` of the source folders, by source folder id (also kept in the state for later runs).
    totals: HashMap<String, u64>,
    /// The previous run may have left state rows whose items the store lost: check them before syncing.
    verify_state: bool,
    /// Invalid characters dropped from data fetched for the item being copied besides the item itself (occurrences).
    extra_removed: usize,
    /// Legacy DNs the address book answered with more than one address (not safe to use in a rule).
    ambiguous: HashSet<String>,
    /// legacyExchangeDNs of the source mailbox (its address book `x500:` entries, and the DNs of the items that resolve to
    /// one of its own addresses): kept on the target account as `x500:` proxy addresses.
    own_dns: Vec<String>,
    /// Source folders left out on purpose (folder id -> path, reason); kept in the state, because a resumed run only
    /// sees hierarchy changes.
    skipped_folders: BTreeMap<String, (String, String)>,
    /// The zone of the mailbox owner, read when the first calendar item needs it.
    mailbox_zone: Option<Option<(String, ex_cal::Zone)>>,
    /// This run copies the In-Place Archive: its folders hang below `archive_root` instead of the message root.
    archive: bool,
    /// Target folder [`ARCHIVE_FOLDER`] (archive runs; `None` in a dry run).
    archive_root: Option<i64>,
    /// `--exclude-folder` entries that apply to this tree (for the archive: those below `Online Archive/`, relative).
    exclude: Vec<String>,
    /// File (in the mailbox state directory) of the exported distribution lists.
    dl_file: &'static str,
    /// This run copies a public folder subtree into a shared mailbox (see [`Migrator::migrate_public_folder`]): the hierarchy
    /// is the whole public folder tree, what lies outside the mapped folder is ignored silently.
    public: bool,
    /// Report path of the folder the run starts at (`Jobs`): the paths of its subfolders are `Jobs/<name>`.
    path_prefix: String,
}

impl Run<'_> {
    /// The mapped public folder itself: its items go to the well-known folder of its class (IPF.Note: Inbox, IPF.Contact:
    /// Contacts, IPF.Appointment: Calendar, IPF.Task: Tasks), any other class to a top-level folder with its name.
    async fn map_public_root(&mut self, root: &SrcFolder, to_public: bool) -> Result<()> {
        // Public folder to public folder: the folder stays a folder of its own, whatever its class.
        let role = if to_public { None } else { publicfolders::well_known_for_class(&root.class).map(|x| x.0) };
        let path = self.path_prefix.clone();
        let parent = root.parent_id.clone().unwrap_or_default();
        self.map_folder(root, &path, role, &parent).await
    }

    /// Reads the client permissions of the copied folders and the addresses of the public folder, writes the report
    /// (`<report dir>/pf-<name>-<key>.{json,txt}` and `-commands.txt`) and notes it in the run's report. Applies nothing.
    async fn public_folder_report(&mut self, map: &PublicFolderMap, root: &SrcFolder) {
        let mut rows = match self.state.folders().await {
            Ok(r) => r,
            Err(e) => {
                self.rep.warnings.push(format!("public folder report: reading the folder map: {e}"));
                return;
            }
        };
        let prefix = map.prefix();
        rows.sort_by_key(|r| (r.src_id != root.id, r.path.to_ascii_lowercase()));
        let mut folders: Vec<publicfolders::FolderAcl> = Vec::new();
        for chunk in rows.chunks(20) {
            let ids: Vec<&str> = chunk.iter().map(|r| r.src_id.as_str()).collect();
            let results: Vec<Result<Option<Vec<crate::mailbox_settings::SrcAce>>, String>> = match self.src.folder_permissions(&ids).await {
                Ok(r) => r.into_iter().map(|x| x.map_err(|e| e.to_string())).collect(),
                Err(e) => ids.iter().map(|_| Err(e.to_string())).collect(),
            };
            for (row, res) in chunk.iter().zip(results) {
                let target_path = if row.src_id == root.id {
                    publicfolders::well_known_for_class(&row.class).map_or_else(|| map.path.last().cloned().unwrap_or_default(), |x| x.1.to_owned())
                } else {
                    row.path.strip_prefix(&format!("{prefix}/")).unwrap_or(&row.path).to_owned()
                };
                let (acl, error) = match res {
                    Ok(Some(a)) => (Some(a), None),
                    Ok(None) => (None, Some("the server returned no permission set".to_owned())),
                    Err(e) => (None, Some(e)),
                };
                folders.push(publicfolders::FolderAcl { path: row.path.clone(), class: row.class.clone(), target_path, acl, error });
            }
        }
        // A mail-enabled public folder is a MailPublicFolder recipient; the address book lists it as `PublicFolder`.
        let (addresses, address_note) = match self.src.resolve(&root.name).await {
            Ok(found) => (publicfolders::addresses_of(&root.name, &found), None),
            Err(e) => (Vec::new(), Some(format!("the address book could not be read ({e}); take the addresses from `Get-MailPublicFolder` on the old server"))),
        };
        let entries: usize = folders.iter().filter_map(|f| f.acl.as_ref()).map(Vec::len).sum();
        let report = publicfolders::build(&publicfolders::ReportInput { map: map.clone(), folders, addresses, address_note });
        if self.dry() {
            self.rep.settings.push(format!("public folder permissions: {entries} entr(ies) read, {} cmdlet line(s) would be written to the report", report.commands.len()));
            return;
        }
        let dir = self.m.opts.report_dir.clone().unwrap_or_else(|| self.m.opts.state_dir.join("public-folders"));
        match publicfolders::write(&dir, map, &report) {
            Ok(files) => {
                self.rep.settings.push(format!(
                    "public folder permissions: {entries} entr(ies) read; report with {} cmdlet line(s) to review (nothing was applied): {}",
                    report.commands.len(),
                    files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ")
                ));
            }
            Err(e) => self.rep.warnings.push(format!("public folder report could not be written to {}: {e}", dir.display())),
        }
    }
}

/// The outcome of reading a calendar item: what to store, or why there is nothing usable to store.
enum CalendarBuild {
    Ready { props: Value, subject: String, cats: Vec<String> },
    Unusable { subject: String, why: String },
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

// ---- follow-up flags and reminders of a message ------------------------------------------------------------------

/// `PSETID_Common` and `PSETID_Task` (`MS-OXPROPS` 1.3.2).
const PSETID_COMMON: uuid::Uuid = uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
const PSETID_LOG: uuid::Uuid = uuid::Uuid::from_u128(0x0006_200a_0000_0000_c000_0000_0000_0046);
const PSETID_TASK: uuid::Uuid = uuid::Uuid::from_u128(0x0006_2003_0000_0000_c000_0000_0000_0046);

/// `PidTagFlagStatus`, `PidTagFlagCompleteTime`, `PidTagFollowupIcon`, `PidTagMessageStatus`, `PidTagToDoItemFlags`.
const TAG_FLAG_STATUS: u16 = 0x1090;
const TAG_FLAG_COMPLETE_TIME: u16 = 0x1091;
const TAG_FOLLOWUP_ICON: u16 = 0x1095;
const TAG_MESSAGE_STATUS: u16 = 0x0E17;
const TAG_TODO_ITEM_FLAGS: u16 = 0x0E2B;

fn common(lid: u32) -> NamedPropKey {
    NamedPropKey::Lid { guid: PSETID_COMMON, lid }
}
fn log(lid: u32) -> NamedPropKey {
    NamedPropKey::Lid { guid: PSETID_LOG, lid }
}
fn task(lid: u32) -> NamedPropKey {
    NamedPropKey::Lid { guid: PSETID_TASK, lid }
}

/// 100 ns ticks between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

/// A `PtypTime` value (100 ns intervals since 1601-01-01).
fn filetime(t: DateTime<Utc>) -> u64 {
    (t.timestamp() * 10_000_000 + i64::from(t.timestamp_subsec_nanos()) / 100 + FILETIME_UNIX_EPOCH) as u64
}

/// One overlay value: the property id and type in the tag, the value in the MS-OXCDATA Nspi dialect.
fn prop_blob(id: u16, v: ex_rules::props::PropValue) -> PropBlob {
    let mut w = ex_rules::wire::Writer::new();
    v.write(&mut w, ex_rules::props::Style::Nspi);
    PropBlob { tag: (u32::from(id) << 16) | u32::from(v.ptype()), value: w.into_vec() }
}

/// Writes the follow-up flag (`Flag`, `Flag.StartDate`, `Flag.DueDate`, `Flag.CompleteDate`) and the mail reminder
/// (`ReminderIsSet`, `ReminderDueBy`, `ReminderMinutesBeforeStart`) of a message into its MAPI property overlay, where
/// Exchange keeps them.
/// `old` is the item's current overlay (an update): only values that are there are removed, so an item that never had
/// a flag or a reminder is not rewritten.
async fn write_mail_props(store: &Store, aid: i64, item_id: i64, m: &MailData, old: Option<&[PropBlob]>) -> Result<()> {
    use ex_rules::props::PropValue;
    let mut set_fixed: Vec<(u16, PropValue)> = Vec::new();
    let mut set_named: Vec<(NamedPropKey, PropValue)> = Vec::new();
    let mut del_fixed: Vec<u16> = Vec::new();
    let mut del_named: Vec<NamedPropKey> = Vec::new();
    match m.flag.status {
        FlagStatus::Flagged => {
            set_fixed.push((TAG_FLAG_STATUS, PropValue::I32(2)));
            set_fixed.push((TAG_MESSAGE_STATUS, PropValue::I32(2)));
            set_fixed.push((TAG_TODO_ITEM_FLAGS, PropValue::I32(if m.is_draft { 8 } else { 1 })));
            if !m.is_draft {
                // ItemColor.Red; a draft gets IsFlagSetForRecipient instead.
                set_fixed.push((TAG_FOLLOWUP_ICON, PropValue::I32(6)));
            }
            set_named.push((common(0x8530), PropValue::Unicode("Flag for follow up".into())));
            set_named.push((common(0x85A4), PropValue::Unicode(m.subject.clone())));
            set_named.push((task(0x8101), PropValue::I32(0)));
            set_named.push((task(0x8102), PropValue::F64(0.0)));
            set_named.push((task(0x811C), PropValue::Bool(false)));
            match m.flag.start {
                Some(s) => set_named.push((common(0x8516), PropValue::SysTime(filetime(s)))),
                None => del_named.push(common(0x8516)),
            }
            match m.flag.due {
                Some(d) => set_named.push((common(0x8517), PropValue::SysTime(filetime(d)))),
                None => del_named.push(common(0x8517)),
            }
            if let Some(r) = m.received {
                set_named.push((common(0x85BF), PropValue::SysTime(filetime(r))));
            }
            del_fixed.push(TAG_FLAG_COMPLETE_TIME);
            del_named.push(task(0x810F));
        }
        FlagStatus::Complete => {
            set_fixed.push((TAG_FLAG_STATUS, PropValue::I32(1)));
            set_fixed.push((TAG_MESSAGE_STATUS, PropValue::I32(2)));
            set_fixed.push((TAG_TODO_ITEM_FLAGS, PropValue::I32(if m.is_draft { 8 } else { 1 })));
            del_fixed.push(TAG_FOLLOWUP_ICON);
            set_named.push((task(0x811C), PropValue::Bool(true)));
            set_named.push((task(0x8102), PropValue::F64(1.0)));
            match m.flag.complete {
                Some(c) => {
                    set_fixed.push((TAG_FLAG_COMPLETE_TIME, PropValue::SysTime(filetime(c))));
                    // `CompleteFlagInternal` stores `CompleteDate` as the date of the completion time; the full time
                    // goes to FlagCompleteTime.
                    let date = c.date_naive().and_hms_opt(0, 0, 0).map(|n| n.and_utc()).unwrap_or(c);
                    set_named.push((task(0x810F), PropValue::SysTime(filetime(date))));
                }
                None => {
                    del_fixed.push(TAG_FLAG_COMPLETE_TIME);
                    del_named.push(task(0x810F));
                }
            }
        }
        FlagStatus::NotFlagged => {
            del_fixed.extend([TAG_FLAG_STATUS, TAG_FLAG_COMPLETE_TIME, TAG_FOLLOWUP_ICON, TAG_MESSAGE_STATUS, TAG_TODO_ITEM_FLAGS]);
            del_named.extend([
                common(0x8530),
                common(0x85A4),
                common(0x85BF),
                common(0x8516),
                common(0x8517),
                task(0x8101),
                task(0x8102),
                task(0x811C),
                task(0x810F),
            ]);
        }
    }
    // Reminder: `PidLidReminderSet` / `PidLidReminderTime` / `PidLidReminderDelta`; `Reminder.SetReminderTo` also
    // writes the signal time (`ReminderNextTime` = due - minutes, 15 when the delta is missing or out of range).
    if m.reminder_set {
        set_named.push((common(0x8503), PropValue::Bool(true)));
        match m.reminder_due {
            Some(due) => {
                set_named.push((common(0x8502), PropValue::SysTime(filetime(due))));
                let delta = m.reminder_minutes.map(i64::from).filter(|v| (0..=2_629_800).contains(v)).unwrap_or(15);
                set_named.push((common(0x8560), PropValue::SysTime(filetime(due - chrono::Duration::minutes(delta)))));
            }
            None => del_named.extend([common(0x8502), common(0x8560)]),
        }
        match m.reminder_minutes {
            Some(delta) => set_named.push((common(0x8501), PropValue::I32(delta as i32))),
            None => del_named.push(common(0x8501)),
        }
    } else {
        del_named.extend([common(0x8503), common(0x8502), common(0x8501), common(0x8560)]);
    }

    let keys: Vec<NamedPropKey> = set_named.iter().map(|(k, _)| k.clone()).collect();
    let ids = if keys.is_empty() { Vec::new() } else { store.named_property_ids(aid, &keys, true).await? };
    let mut set: Vec<PropBlob> = set_fixed.into_iter().map(|(id, v)| prop_blob(id, v)).collect();
    for ((_, v), id) in set_named.into_iter().zip(ids) {
        if let Some(id) = id {
            set.push(prop_blob(id, v));
        }
    }
    let mut delete: Vec<u16> = Vec::new();
    if let Some(old) = old {
        let has = |id: u16| old.iter().any(|p| (p.tag >> 16) as u16 == id);
        delete.extend(del_fixed.into_iter().filter(|id| has(*id)));
        if !del_named.is_empty() {
            let ids = store.named_property_ids(aid, &del_named, false).await?;
            delete.extend(ids.into_iter().flatten().filter(|id| has(*id)));
        }
    }
    if set.is_empty() && delete.is_empty() {
        return Ok(());
    }
    store.set_item_overlay(aid, item_id, &set, &delete).await?;
    Ok(())
}

/// The journal's log fields and the common Companies / Billing / Mileage as the MAPI properties Exchange keeps them in
/// (`NamedPropInfo.Log`: `PidLidLogType` 0x8700, `LogStart` 0x8706, `LogDuration` 0x8707, `LogEnd` 0x8708, `LogFlags` 0x870C,
/// `LogDocumentPrinted/Saved/Routed/Posted` 0x870E..0x8711, `LogTypeDesc` 0x8712; `PidLidCompanies` 0x8539,
/// `PidLidBilling` 0x8535, `PidLidMileage` 0x8534). Values the source no longer has are removed.
async fn write_journal_props(store: &Store, aid: i64, item_id: i64, j: &convert::Journal) -> Result<()> {
    use ex_rules::props::PropValue;
    let mut set: Vec<(NamedPropKey, PropValue)> = Vec::new();
    let mut del: Vec<NamedPropKey> = Vec::new();
    let mut put = |k: NamedPropKey, v: Option<PropValue>| match v {
        Some(v) => set.push((k, v)),
        None => del.push(k),
    };
    put(log(0x8700), j.log_type.clone().map(PropValue::Unicode));
    put(log(0x8706), j.start.map(|t| PropValue::SysTime(filetime(t))));
    put(log(0x8707), j.duration.map(PropValue::I32));
    put(log(0x8708), j.end.map(|t| PropValue::SysTime(filetime(t))));
    put(log(0x870C), j.flags.map(PropValue::I32));
    put(log(0x870E), j.doc_printed.map(PropValue::Bool));
    put(log(0x870F), j.doc_saved.map(PropValue::Bool));
    put(log(0x8710), j.doc_routed.map(PropValue::Bool));
    put(log(0x8711), j.doc_posted.map(PropValue::Bool));
    put(log(0x8712), j.type_desc.clone().map(PropValue::Unicode));
    put(common(0x8539), (!j.companies.is_empty()).then(|| PropValue::MvUnicode(j.companies.clone())));
    put(common(0x8535), j.billing.clone().map(PropValue::Unicode));
    put(common(0x8534), j.mileage.clone().map(PropValue::Unicode));
    let keys: Vec<NamedPropKey> = set.iter().map(|(k, _)| k.clone()).collect();
    let ids = if keys.is_empty() { Vec::new() } else { store.named_property_ids(aid, &keys, true).await? };
    let blobs: Vec<PropBlob> = set.into_iter().zip(ids).filter_map(|((_, v), id)| id.map(|id| prop_blob(id, v))).collect();
    let old = store.item_overlay(aid, item_id).await?;
    let delete: Vec<u16> = if del.is_empty() {
        Vec::new()
    } else {
        store.named_property_ids(aid, &del, false).await?.into_iter().flatten().filter(|id| old.iter().any(|p| (p.tag >> 16) as u16 == *id)).collect()
    };
    if blobs.iter().all(|b| old.contains(b)) && delete.is_empty() {
        return Ok(());
    }
    store.set_item_overlay(aid, item_id, &blobs, &delete).await?;
    Ok(())
}

/// How long after a run with `Durability::Normal` the operating system may still hold unwritten store data.
const UNFLUSHED_WINDOW_SECS: u64 = 600;

impl Migrator {
    /// The state db and the store are two SQLite files with no common commit. With `Durability::Full` the store
    /// commit is on disk before the state row is written, so the state can never be ahead. With `Normal` the store's
    /// last commits (and message files) may be lost in a power failure while the state rows survive (or are written
    /// back first). A previous run that used `Normal` and ended abnormally or less than ten minutes ago is therefore
    /// checked: state rows whose item is gone from the store are dropped and the folder is listed again.
    async fn previous_run_may_be_ahead(&self, state: &State) -> Result<bool> {
        let prev_normal = state.meta("run_durability").await?.as_deref() == Some("normal");
        let open = state.meta("run_open").await?.as_deref() == Some("1");
        let end: u64 = state.meta("run_end").await?.and_then(|v| v.parse().ok()).unwrap_or(0);
        let may = prev_normal && (open || unix_now().saturating_sub(end) < UNFLUSHED_WINDOW_SECS);
        state.set_meta("run_durability", if self.opts.durability == Durability::Normal { "normal" } else { "full" }).await?;
        state.set_meta("run_open", "1").await?;
        Ok(may)
    }
}

impl Run<'_> {
    /// True once an interrupt was requested; the run then returns at the next item boundary.
    fn stopped(&mut self) -> bool {
        if self.m.opts.cancel.load(Ordering::Relaxed) {
            self.rep.interrupted = true;
            true
        } else {
            false
        }
    }

    fn tick(&self, bytes: u64) {
        self.m.opts.progress.item(bytes);
    }

    fn say(&self, msg: impl AsRef<str>) {
        self.m.say(msg);
    }

    fn dry(&self) -> bool {
        self.m.opts.dry_run
    }

    fn store(&self) -> Result<(&Store, i64)> {
        match (&self.m.store, &self.acct) {
            (Some(s), Some(a)) => Ok((s, a.id)),
            _ => Err(anyhow!("no target account (dry run)")),
        }
    }

    // ------------------------------------------------------------------ folders

    async fn sync_folders(&mut self) -> Result<()> {
        let dist = std::mem::take(&mut self.dist);
        let root_id = dist.iter().find(|(n, _)| n == "msgfolderroot").map(|(_, f)| f.id.clone()).ok_or_else(|| anyhow!("the mailbox has no msgfolderroot"))?;
        let mut roles: HashMap<String, FolderRole> = HashMap::new();
        let mut system: HashSet<String> = HashSet::new();
        for (name, f) in &dist {
            if let Some(r) = role_of_distinguished(name) {
                roles.insert(f.id.clone(), r);
            } else if matches!(name.as_str(), "syncissues" | "conflicts" | "localfailures" | "serverfailures" | "conversationhistory") {
                system.insert(f.id.clone());
            }
        }
        self.load_skipped_folders().await;
        let mut hstate = self.state.meta("hierarchy_state").await?.unwrap_or_default();
        // The folder sync only reports changes: when the exclusions differ from the last run's, read the whole
        // hierarchy again, so folders that are no longer excluded are picked up (and new exclusions are listed).
        let mut ex: Vec<String> = self.exclude.iter().map(|e| e.trim_matches('/').to_ascii_lowercase()).collect();
        ex.sort();
        let ex_key = ex.join("\n");
        let ex_changed = self.state.meta("exclude_folders").await?.unwrap_or_default() != ex_key;
        if ex_changed && !hstate.is_empty() {
            hstate.clear();
        }
        if ex_changed {
            self.skipped_folders.clear();
        }
        let mut paths: HashMap<String, String> = self.state.folders().await?.into_iter().map(|f| (f.src_id, f.path)).collect();
        let mut sync = self.src.sync_hierarchy(&hstate).await;
        if let Err(e) = &sync
            && e.code() == Some("ErrorInvalidSyncStateData")
        {
            self.rep.warnings.push("folder sync state was rejected by the server; re-reading the whole hierarchy".into());
            hstate.clear();
            sync = self.src.sync_hierarchy("").await;
        }
        let mut sync = sync.context("SyncFolderHierarchy")?;
        loop {
            let mut pending: Vec<SrcFolder> = sync.created.iter().chain(sync.updated.iter()).cloned().collect();
            // Parents before children; folders whose parent is unknown (skipped or system) are skipped too.
            loop {
                let mut progress = false;
                let mut rest = Vec::new();
                for f in pending {
                    let parent_path = match &f.parent_id {
                        Some(p) if *p == root_id => Some(self.path_prefix.clone()),
                        Some(p) => paths.get(p).cloned(),
                        None => None,
                    };
                    let Some(parent_path) = parent_path else {
                        rest.push(f);
                        continue;
                    };
                    progress = true;
                    let path = if parent_path.is_empty() { f.name.clone() } else { format!("{parent_path}/{}", f.name) };
                    if let Some(why) = skip_reason(&f, &path, &system, &self.exclude) {
                        self.say(format!("  folder {path}: skipped ({why})"));
                        self.skipped_folders.insert(f.id.clone(), (path.clone(), why));
                        // Children of a skipped folder have no known parent and drop out below.
                        continue;
                    }
                    paths.insert(f.id.clone(), path.clone());
                    self.map_folder(&f, &path, roles.get(&f.id).copied(), &root_id).await?;
                }
                pending = rest;
                if !progress || pending.is_empty() {
                    break;
                }
            }
            for f in pending {
                // The public folder tree holds every other public folder too: those are not ours to list.
                if self.public {
                    continue;
                }
                self.say(format!("  folder {}: skipped (parent not migrated)", f.name));
                self.skipped_folders.insert(f.id.clone(), (f.name.clone(), "inside a folder that is not copied".into()));
            }
            for id in &sync.deleted {
                self.delete_folder(id).await?;
                paths.remove(id);
                self.skipped_folders.remove(id);
            }
            self.save_skipped_folders().await;
            hstate = sync.state.clone();
            if !self.dry() {
                self.state.set_meta("hierarchy_state", &hstate).await?;
            }
            if sync.includes_last || self.stopped() {
                break;
            }
            sync = self.src.sync_hierarchy(&hstate).await.context("SyncFolderHierarchy")?;
        }
        if !self.dry() && !self.stopped() {
            self.state.set_meta("exclude_folders", &ex_key).await?;
        }
        Ok(())
    }

    async fn load_skipped_folders(&mut self) {
        let saved = self.state.meta("skipped_folders").await.ok().flatten().and_then(|v| serde_json::from_str::<Vec<(String, String, String)>>(&v).ok()).unwrap_or_default();
        self.skipped_folders = saved.into_iter().map(|(id, path, why)| (id, (path, why))).collect();
    }

    async fn save_skipped_folders(&self) {
        if self.dry() {
            return;
        }
        let list: Vec<(&String, &String, &String)> = self.skipped_folders.iter().map(|(id, (p, w))| (id, p, w)).collect();
        if let Ok(v) = serde_json::to_string(&list) {
            let _ = self.state.set_meta("skipped_folders", &v).await;
        }
    }

    async fn map_folder(&mut self, f: &SrcFolder, path: &str, role: Option<FolderRole>, root_id: &str) -> Result<()> {
        if let Some(t) = f.total.filter(|t| *t >= 0) {
            self.totals.insert(f.id.clone(), t as u64);
            if !self.dry() {
                self.state.set_meta(&format!("total:{}", f.id), &t.to_string()).await?;
            }
        }
        let existing = self.state.folder(&f.id).await?;
        let parent_src = f.parent_id.clone().filter(|p| p != root_id);
        let class = if f.class.is_empty() { "IPF.Note".to_owned() } else { f.class.clone() };
        let tgt_id = if self.dry() {
            if existing.is_none() && role.is_none() {
                self.rep.folders_created += 1;
            }
            existing.as_ref().map_or(0, |e| e.tgt_id)
        } else {
            let (store, aid) = self.store()?;
            match (&existing, role) {
                (Some(e), _) => {
                    // Renamed or moved at the source?
                    let tgt = store.folder(aid, e.tgt_id).await;
                    match tgt {
                        Ok(t) if role.is_none() => {
                            let parent_tgt = match &parent_src {
                                Some(p) => self.state.folder(p).await?.map(|r| r.tgt_id),
                                None => Some(match self.archive_root {
                                    Some(r) => r,
                                    None => store.folder_by_role(aid, FolderRole::MsgFolderRoot).await?.id,
                                }),
                            };
                            let name_changed = !t.display_name.eq_ignore_ascii_case(&f.name);
                            let moved = parent_tgt.is_some() && t.parent_id != parent_tgt;
                            if name_changed || moved {
                                store.update_folder(aid, t.id, name_changed.then_some(f.name.as_str()), if moved { parent_tgt } else { None }).await?;
                                self.say(format!("  folder {path}: renamed/moved"));
                            }
                            t.id
                        }
                        Ok(t) => t.id,
                        Err(ex_store::Error::NotFound) => self.create_target_folder(f, &class, parent_src.as_deref(), role).await?,
                        Err(e) => return Err(e.into()),
                    }
                }
                (None, _) => {
                    let id = self.create_target_folder(f, &class, parent_src.as_deref(), role).await?;
                    if role.is_none() {
                        self.rep.folders_created += 1;
                        self.say(format!("  folder {path}: created"));
                    }
                    id
                }
            }
        };
        let row = FolderRow {
            src_id: f.id.clone(),
            tgt_id,
            path: path.to_owned(),
            class,
            parent_src,
            sync_state: existing.map(|e| e.sync_state).unwrap_or_default(),
            role: role.map(|r| r.as_str().to_owned()),
        };
        self.state.put_folder(&row).await?;
        Ok(())
    }

    async fn create_target_folder(&mut self, f: &SrcFolder, class: &str, parent_src: Option<&str>, role: Option<FolderRole>) -> Result<i64> {
        let (store, aid) = self.store()?;
        if let Some(role) = role {
            let t = store.folder_by_role(aid, role).await?;
            if t.hidden {
                store.set_folder_hidden(aid, t.id, false).await?;
            }
            return Ok(t.id);
        }
        let parent_tgt = match parent_src {
            Some(p) => self.state.folder(p).await?.map(|r| r.tgt_id).ok_or_else(|| anyhow!("parent folder of {} is not mapped", f.name))?,
            None => match self.archive_root {
                Some(r) => r,
                None => store.folder_by_role(aid, FolderRole::MsgFolderRoot).await?.id,
            },
        };
        match store.create_folder(aid, parent_tgt, &f.name, class).await {
            Ok(t) => Ok(t.id),
            Err(ex_store::Error::Conflict(_)) => {
                // A same-named sibling exists (earlier run without state, or a hidden default folder such as Archive): adopt it.
                let sib = store.folders_all(aid).await?.into_iter().find(|x| x.parent_id == Some(parent_tgt) && x.display_name.eq_ignore_ascii_case(&f.name));
                match sib {
                    Some(s) => {
                        if s.hidden {
                            store.set_folder_hidden(aid, s.id, false).await?;
                        }
                        Ok(s.id)
                    }
                    None => Err(anyhow!("cannot create folder {}", f.name)),
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    async fn delete_folder(&mut self, src_id: &str) -> Result<()> {
        let Some(row) = self.state.folder(src_id).await? else { return Ok(()) };
        if !self.dry() && row.role.is_none() {
            let (store, aid) = self.store()?;
            match store.delete_folder(aid, row.tgt_id).await {
                Ok(()) | Err(ex_store::Error::NotFound) => {}
                Err(e) => self.rep.warnings.push(format!("could not delete folder {}: {e}", row.path)),
            }
        }
        self.say(format!("  folder {}: deleted at the source", row.path));
        if !self.dry() {
            self.state.delete_folder(src_id).await?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------ items

    async fn sync_all_items(&mut self) -> Result<()> {
        let mut folders = self.state.folders().await?;
        // Mail first (people look there first), then the rest; stable by path.
        folders.sort_by_key(|f| (!f.class.to_ascii_lowercase().starts_with("ipf.note"), f.path.to_ascii_lowercase()));
        if self.verify_state && !self.dry() {
            self.verify_after_unclean_end(&mut folders).await?;
        }
        // Each folder once, whatever the state holds.
        let mut once = HashSet::new();
        folders.retain(|f| once.insert(f.src_id.clone()));
        // `--exclude-folder` also holds on later runs (the hierarchy sync only reports changes): what an earlier run
        // copied stays, nothing more is copied.
        let mut left_out: Vec<(String, String)> = self.skipped_folders.values().cloned().collect();
        let exclude = self.exclude.clone();
        folders.retain(|f| {
            let hit = excluded_by(&f.path, &exclude);
            if hit {
                left_out.push((f.path.clone(), "excluded by --exclude-folder".into()));
            }
            !hit
        });
        left_out.sort();
        left_out.dedup();
        self.rep.skipped_folders = left_out;
        self.rep.folders_total = folders.len() as u64;
        let progress = self.m.opts.progress.clone();
        progress.set_folders_total(folders.len() as u64);
        if !self.rep.skipped_folders.is_empty() {
            self.say(format!("  folders not copied on purpose: {}", describe_skipped(&self.rep.skipped_folders)));
        }
        progress.phase(&format!(
            "{} {} folder(s){}",
            if self.dry() { "counting the items of" } else { "copying" },
            folders.len(),
            if self.archive {
                " of the In-Place Archive"
            } else if self.public {
                " of the public folder"
            } else {
                ""
            }
        ));
        let mut quiet_folders = 0u64;
        for f in folders {
            if self.stopped() {
                break;
            }
            let mut fr = FolderReport { path: f.path.clone(), ..Default::default() };
            // Items already handled by earlier runs count towards the folder's total (a resumed folder starts part-way).
            let total = match self.totals.get(&f.src_id) {
                Some(t) => Some(*t),
                None => self.state.meta(&format!("total:{}", f.src_id)).await?.and_then(|v| v.parse().ok()),
            };
            let done = if self.dry() || f.sync_state.is_empty() { 0 } else { self.state.count_items(&f.src_id).await?.max(0) as u64 };
            progress.begin_folder(&f.path, done, total);
            if let Err(e) = self.sync_folder(&f, &mut fr).await {
                fr.errors += 1;
                self.rep.errors.push(format!("folder {}: {e:#}", f.path));
            }
            progress.end_folder();
            if fr.created + fr.updated + fr.deleted + fr.skipped + fr.errors == 0 {
                quiet_folders += 1;
            } else {
                self.say(format!("  {}: +{} ~{} -{} skipped {} errors {}", f.path, fr.created, fr.updated, fr.deleted, fr.skipped, fr.errors));
            }
            self.rep.folders.push(fr);
        }
        if quiet_folders > 0 {
            self.say(format!("  {quiet_folders} folder(s) had nothing new"));
        }
        if !self.dry() {
            self.rep.failed_items = self.state.problems(None).await?.iter().filter(|p| p.reason.starts_with("error")).count() as u64;
        }
        Ok(())
    }

    /// Drops state rows whose item the store no longer has (a power failure after a `Durability::Normal` run) and
    /// resets the folder's sync state, so the next listing copies those items again.
    async fn verify_after_unclean_end(&mut self, folders: &mut [FolderRow]) -> Result<()> {
        let (store, aid) = self.store()?;
        let (store, aid) = (store.clone(), aid);
        for f in folders.iter_mut() {
            let in_folder: HashSet<i64> = store.items(aid, f.tgt_id).await.map(|v| v.into_iter().map(|i| i.id).collect()).unwrap_or_default();
            let mut lost = 0u64;
            for row in self.state_items(&f.src_id).await? {
                // An item the user moved to another folder of the target still exists: leave it alone.
                if row.tgt_id > 0 && !in_folder.contains(&row.tgt_id) && store.item(aid, row.tgt_id).await.is_err() {
                    self.state.delete_item(&row.src_id).await?;
                    lost += 1;
                }
            }
            if lost > 0 {
                self.state.set_folder_state(&f.src_id, "").await?;
                f.sync_state.clear();
                self.rep.warnings.push(format!("{}: {lost} item(s) recorded by the previous run are missing from the store (it ended abnormally); copying them again", f.path));
            }
        }
        Ok(())
    }

    async fn sync_folder(&mut self, f: &FolderRow, fr: &mut FolderReport) -> Result<()> {
        if !self.dry() {
            self.retry_problems(f, fr).await?;
        }
        let mut sync_state = if self.dry() { String::new() } else { f.sync_state.clone() };
        let batch = if self.dry() { 512 } else { self.m.opts.sync_batch };
        let mut seen: Option<HashSet<String>> = None;
        loop {
            if self.stopped() {
                return Ok(());
            }
            let res = self.src.sync_items(&f.src_id, &sync_state, batch).await;
            let sync = match res {
                Ok(s) => s,
                Err(e) if e.code() == Some("ErrorInvalidSyncStateData") && !sync_state.is_empty() => {
                    self.rep.warnings.push(format!("sync state of {} was rejected; copying the folder again (items already copied are matched by id)", f.path));
                    sync_state.clear();
                    seen = Some(HashSet::new());
                    continue;
                }
                Err(e) if e.is_not_found() => {
                    self.rep.warnings.push(format!("folder {} no longer exists at the source", f.path));
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            };
            if let Some(s) = &mut seen {
                s.extend(sync.changes.iter().filter(|c| c.kind != ChangeKind::Delete).map(|c| c.id.clone()));
            }
            self.apply_changes(f, &sync.changes, fr).await?;
            if self.stopped() {
                // Not every change of this batch was handled: keep the old sync state, the next run lists the batch again
                // (items already copied are recognised by id and change key).
                return Ok(());
            }
            sync_state = sync.state;
            if !self.dry() {
                self.state.set_folder_state(&f.src_id, &sync_state).await?;
            }
            if sync.includes_last {
                break;
            }
        }
        if !self.dry() && !self.stopped() {
            self.repair_calendar(f).await?;
            self.repair_mail_class(f).await?;
            self.repair_distlists(f, fr).await?;
        }
        if let (Some(seen), false) = (seen, self.dry()) {
            // After a state reset deletions were not reported: drop mapped items that no longer exist.
            let stale: Vec<ItemRow> = self.state_items(&f.src_id).await?.into_iter().filter(|i| !seen.contains(&i.src_id)).collect();
            for i in stale {
                self.delete_target_item(&i).await?;
                fr.deleted += 1;
            }
        }
        Ok(())
    }

    async fn state_items(&self, folder_src: &str) -> Result<Vec<ItemRow>> {
        // `sample_items` with a huge limit doubles as "all items of the folder".
        Ok(self.state.sample_items(folder_src, i64::MAX).await?)
    }

    /// `GetItem` (metadata) for `ids`; when the whole request fails, one id at a time, so a bad item costs only itself.
    async fn meta_each(&self, ids: &[&str]) -> Vec<crate::source::ItemResult> {
        match self.src.get_items_meta(ids).await {
            Ok(v) => v,
            Err(e) if ids.len() > 1 => {
                let _ = e;
                let mut out = Vec::new();
                for id in ids {
                    out.push(match self.src.get_items_meta(&[id]).await {
                        Ok(mut v) if !v.is_empty() => v.swap_remove(0),
                        Ok(_) => Err(crate::ews::EwsError::Parse("GetItem returned no message".into())),
                        Err(e) => Err(e),
                    });
                }
                out
            }
            Err(e) => vec![Err(e)],
        }
    }

    /// Items that failed in an earlier run are fetched again first (their sync state has moved on, so the item
    /// listing does not offer them again). Never fails the folder: what cannot be read stays recorded as failed.
    async fn retry_problems(&mut self, f: &FolderRow, fr: &mut FolderReport) -> Result<()> {
        let problems: Vec<Problem> = self.state.problems(Some(&f.src_id)).await?.into_iter().filter(|p| p.reason.starts_with("error")).collect();
        if problems.is_empty() {
            return Ok(());
        }
        self.say(format!("  {}: retrying {} item(s) that failed before", f.path, problems.len()));
        for chunk in problems.chunks(25) {
            if self.stopped() {
                return Ok(());
            }
            let ids: Vec<&str> = chunk.iter().map(|p| p.src_id.as_str()).collect();
            let metas = self.meta_each(&ids).await;
            let mut real = Vec::new();
            for (p, m) in chunk.iter().zip(metas) {
                match m {
                    // The element and class are unknown until the metadata is read: classify, then copy.
                    Ok(n) => real.push(ItemChange {
                        kind: ChangeKind::Create,
                        id: p.src_id.clone(),
                        change_key: String::new(),
                        element: n.name.clone(),
                        class: n.text_of("ItemClass").unwrap_or_default().to_owned(),
                        size: n.int_of("Size").unwrap_or(0),
                        is_read: None,
                    }),
                    Err(e) if e.is_not_found() => self.state.delete_problem(&p.src_id).await?,
                    Err(e) => {
                        fr.errors += 1;
                        self.rep.errors.push(format!("{}: item {} ({}): could not be read again: {e}", f.path, short(&p.src_id), p.subject));
                    }
                }
            }
            self.apply_changes(f, &real, fr).await?;
        }
        Ok(())
    }

    async fn apply_changes(&mut self, f: &FolderRow, changes: &[ItemChange], fr: &mut FolderReport) -> Result<()> {
        // Deletions and read-state changes first, then new and changed items.
        for c in changes.iter().filter(|c| c.kind == ChangeKind::Delete) {
            if self.dry() {
                continue;
            }
            if let Some(row) = self.state.item(&c.id).await? {
                self.delete_target_item(&row).await?;
                fr.deleted += 1;
            }
            self.state.delete_problem(&c.id).await?;
            self.tick(0);
        }
        for c in changes.iter().filter(|c| c.kind == ChangeKind::ReadFlag) {
            if self.dry() {
                continue;
            }
            if let (Some(row), Some(read)) = (self.state.item(&c.id).await?, c.is_read) {
                let (store, aid) = self.store()?;
                if let Ok(item) = store.item(aid, row.tgt_id).await {
                    let flags = if read { item.flags.with(Flags::SEEN) } else { item.flags.without(Flags::SEEN) };
                    if flags != item.flags {
                        store.set_flags(aid, item.id, flags, None).await?;
                        fr.updated += 1;
                    }
                }
            }
            self.tick(0);
        }
        let mut todo: Vec<&ItemChange> = Vec::new();
        for c in changes.iter().filter(|c| matches!(c.kind, ChangeKind::Create | ChangeKind::Update)) {
            if self.dry() {
                fr.created += 1;
                fr.bytes += c.size.max(0) as u64;
                self.tick(c.size.max(0) as u64);
                continue;
            }
            if let Some(row) = self.state.item(&c.id).await?
                && row.change_key == c.change_key
                && !c.change_key.is_empty()
            {
                self.tick(0);
                continue; // already current (resumed pass)
            }
            if c.size > 0 && c.size as u64 > self.m.opts.max_item_bytes {
                self.skip(f, fr, c, &format!("skipped: larger than the {} MiB limit", self.m.opts.max_item_bytes >> 20)).await?;
                continue;
            }
            todo.push(c);
        }
        let mut by_group: BTreeMap<u8, (Group, Vec<&ItemChange>)> = BTreeMap::new();
        for c in todo {
            let g = group_of(&c.element, &c.class);
            by_group.entry(g as u8).or_insert((g, Vec::new())).1.push(c);
        }
        for (_, (group, list)) in by_group {
            for b in chunk(&list, self.m.opts.fetch_items, self.m.opts.fetch_bytes) {
                if self.stopped() {
                    return Ok(());
                }
                self.copy_batch(f, group, &b, fr).await?;
            }
        }
        Ok(())
    }

    async fn skip(&mut self, f: &FolderRow, fr: &mut FolderReport, c: &ItemChange, reason: &str) -> Result<()> {
        fr.skipped += 1;
        self.tick(0);
        *self.rep.skipped.entry(reason.trim_start_matches("skipped: ").to_owned()).or_default() += 1;
        self.state.put_problem(&Problem { src_id: c.id.clone(), folder_src: f.src_id.clone(), subject: String::new(), reason: reason.to_owned(), attempts: 0 }).await?;
        Ok(())
    }

    /// What identifies an item for the user, read again from the source when the failed fetch did not give it.
    async fn describe_remote(&self, id: &str) -> String {
        match self.src.get_items_meta(&[id]).await {
            Ok(mut v) if !v.is_empty() => match v.swap_remove(0) {
                Ok(n) => describe_node(&n),
                Err(e) => format!("subject and date could not be read either: {e}"),
            },
            Ok(_) => "subject and date could not be read either".to_owned(),
            Err(e) => format!("subject and date could not be read either: {e}"),
        }
    }

    /// `subject` is the description (see [`describe_node`]); it is kept with the failed item for the next run.
    async fn fail(&mut self, f: &FolderRow, fr: &mut FolderReport, id: &str, subject: &str, why: &str) -> Result<()> {
        fr.errors += 1;
        self.tick(0);
        self.rep.errors.push(format!("{}: item {} ({}): {why}", f.path, short(id), subject));
        self.state.put_problem(&Problem { src_id: id.to_owned(), folder_src: f.src_id.clone(), subject: subject.to_owned(), reason: format!("error: {why}"), attempts: 0 }).await?;
        Ok(())
    }

    async fn delete_target_item(&mut self, row: &ItemRow) -> Result<()> {
        if row.tgt_id > 0 {
            let (store, aid) = self.store()?;
            match store.delete_item(aid, row.tgt_id).await {
                Ok(()) | Err(ex_store::Error::NotFound) => {}
                Err(e) => return Err(e.into()),
            }
        }
        if row.kind == "distlist" {
            self.update_distlists(&row.src_id, None)?;
        }
        self.state.delete_item(&row.src_id).await?;
        Ok(())
    }

    async fn copy_batch(&mut self, f: &FolderRow, group: Group, batch: &[&ItemChange], fr: &mut FolderReport) -> Result<()> {
        let ids: Vec<&str> = batch.iter().map(|c| c.id.as_str()).collect();
        let results = match self.src.get_items(group, &ids).await {
            Ok(r) => r,
            Err(e) => {
                // One bad item must not sink the batch: retry singly.
                if batch.len() > 1 {
                    for c in batch {
                        Box::pin(self.copy_batch(f, group, &[*c], fr)).await?;
                    }
                    return Ok(());
                }
                let who = self.describe_remote(&batch[0].id).await;
                self.fail(f, fr, &batch[0].id, &who, &e.to_string()).await?;
                return Ok(());
            }
        };
        for (c, res) in batch.iter().zip(results) {
            // An interrupt is honoured between items; the rest of the batch is fetched again by the next run.
            if self.stopped() {
                return Ok(());
            }
            match res {
                Err(e) if e.is_not_found() => {
                    // Deleted since the sync; the next pass reports the deletion.
                    self.state.delete_problem(&c.id).await?;
                    self.tick(0);
                }
                Err(e) => {
                    let who = self.describe_remote(&c.id).await;
                    self.fail(f, fr, &c.id, &who, &e.to_string()).await?
                }
                Ok(node) => {
                    let who = describe_node(&node);
                    let before = fr.bytes;
                    self.extra_removed = 0;
                    let removed = node.removed_total();
                    match self.copy_item(f, group, c, node, fr).await {
                        Ok(()) => {
                            self.state.delete_problem(&c.id).await?;
                            self.tick(fr.bytes - before);
                            let removed = removed + std::mem::take(&mut self.extra_removed);
                            if removed > 0 {
                                self.rep.warnings.push(format!(
                                    "{}: item {} ({who}): {removed} invalid character(s) removed (the old server sent characters XML 1.0 does not allow, such as U+0000)",
                                    f.path,
                                    short(&c.id)
                                ));
                            }
                        }
                        Err(e) => self.fail(f, fr, &c.id, &who, &format!("{e:#}")).await?,
                    }
                }
            }
        }
        Ok(())
    }

    async fn copy_item(&mut self, f: &FolderRow, group: Group, c: &ItemChange, node: crate::xml::Node, fr: &mut FolderReport) -> Result<()> {
        let existing = self.state.item(&c.id).await?;
        let (store, aid) = self.store()?;
        let (store, aid) = (store.clone(), aid);
        // The target item behind an existing mapping (it may have been deleted on the target).
        let existing = match existing {
            Some(r) if r.tgt_id > 0 => store.item(aid, r.tgt_id).await.ok().map(|i| (r, i)),
            Some(r) => Some((r.clone(), ex_store_item_placeholder(&r))),
            None => None,
        };
        let size = c.size.max(0) as u64;
        match group {
            Group::Mail => {
                let m = convert::parse_mail(&node).map_err(|e| anyhow!(e))?;
                self.copy_mail(f, c, m, existing.map(|e| e.1), &store, aid, fr).await
            }
            Group::Calendar => match self.build_calendar(node).await? {
                CalendarBuild::Ready { props, subject, cats } => {
                    let class = ex_pim::CLASS_APPOINTMENT;
                    self.write_pim(f, c, existing.map(|e| e.1), class, subject, props, cats, "calendar", fr, size).await
                }
                CalendarBuild::Unusable { subject, why } => {
                    // Not an error of this tool: the source has nothing to copy. Named, so the user can look at the item.
                    fr.skipped += 1;
                    *self.rep.skipped.entry("calendar items the source sent without a usable start time (listed as warnings)".into()).or_default() += 1;
                    self.rep.warnings.push(format!("{}: calendar item \"{subject}\" ({}) not copied: {why}", f.path, short(&c.id)));
                    Ok(())
                }
            },
            Group::Contact => {
                let (mut contact, atts) = convert::parse_contact(&node);
                self.fetch_attachments(&atts, &mut contact.attachments, Some(&mut contact.picture)).await;
                let subject = convert::contact_subject(&contact, node.text_of("Subject").unwrap_or_default());
                let cats = contact.categories.clone();
                self.write_pim(f, c, existing.map(|e| e.1), ex_pim::CLASS_CONTACT, subject, contact.to_props(), cats, "contact", fr, size).await
            }
            Group::Task => {
                let (mut task, atts) = convert::parse_task(&node);
                self.fetch_attachments(&atts, &mut task.attachments, None).await;
                let cats = task.categories.clone();
                self.write_pim(f, c, existing.map(|e| e.1), ex_pim::CLASS_TASK, task.subject.clone(), task.to_props(), cats, "task", fr, size).await
            }
            Group::Journal => {
                // An earlier version stored the entry as a mail note (MIME): the property item replaces it.
                let existing = match existing {
                    Some((r, i)) if r.kind != "journal" && i.id > 0 => {
                        store.delete_item(aid, i.id).await?;
                        None
                    }
                    Some((_, i)) => Some(i),
                    None => None,
                };
                let j = convert::parse_journal(&node);
                let cats = j.note.categories.clone();
                self.write_pim(f, c, existing, "IPM.Activity", j.note.subject.clone(), j.note.to_props(), cats, "journal", fr, size).await?;
                if let Some(row) = self.state.item(&c.id).await?.filter(|r| r.tgt_id > 0) {
                    write_journal_props(&store, aid, row.tgt_id, &j).await?;
                }
                Ok(())
            }
            Group::Note => {
                let note = convert::parse_note(&node);
                let cats = note.categories.clone();
                self.write_pim(f, c, existing.map(|e| e.1), ex_pim::CLASS_NOTE, note.subject.clone(), note.to_props(), cats, "note", fr, size).await
            }
            Group::DistList => {
                // Members the source's address book names by legacy DN become SMTP addresses, as in calendar items.
                for dn in convert::legacy_addresses(&node) {
                    self.resolve_dn(&dn).await;
                }
                let d = convert::parse_distlist(&node, &self.ctx);
                // Members that are contacts point at the contact's item on the target when that is already copied.
                let mut contacts: HashMap<String, i64> = HashMap::new();
                for src in d.members.iter().filter_map(|m| m.source_item.as_ref()) {
                    if let Some(r) = self.state.item(src).await?.filter(|r| r.tgt_id > 0) {
                        contacts.insert(src.clone(), r.tgt_id);
                    }
                }
                self.update_distlists(&c.id, Some(&d))?;
                // A list an older version only exported to distribution-lists.json has no item on the target yet.
                let existing = existing.map(|e| e.1).filter(|i| i.id > 0);
                let subject = if d.name.is_empty() { node.text_of("Subject").unwrap_or_default().to_owned() } else { d.name.clone() };
                self.write_pim(f, c, existing, "IPM.DistList", subject, d.to_props(&contacts), d.categories.clone(), "distlist", fr, size).await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn copy_mail(&mut self, f: &FolderRow, c: &ItemChange, m: MailData, existing: Option<ex_store::Item>, store: &Store, aid: i64, fr: &mut FolderReport) -> Result<()> {
        let flags = convert::mail_flags(&m);
        let received = m.received.or(m.sent);
        match existing {
            Some(item) => {
                let current = store.item_content(&item).await.unwrap_or_default();
                if current != m.mime {
                    store.replace_message_content(aid, item.id, &m.mime).await?;
                }
                store.set_flags(aid, item.id, flags, Some(&m.categories)).await?;
                if item.item_class != convert::target_class(&m.class) {
                    store.update_message(aid, item.id, ex_store::MessageUpdate { item_class: Some(convert::target_class(&m.class).to_owned()), ..Default::default() }).await?;
                }
                // The flag dates and the reminder live in the message's MAPI properties; values the source no longer has are removed.
                let old = store.item_overlay(aid, item.id).await.unwrap_or_default();
                write_mail_props(store, aid, item.id, &m, Some(&old)).await?;
                self.state.put_item(&ItemRow { src_id: c.id.clone(), folder_src: f.src_id.clone(), tgt_id: item.id, change_key: c.change_key.clone(), kind: "mail".into(), conv_rev: convert::MAIL_REV, ..Default::default() }).await?;
                fr.updated += 1;
            }
            None => {
                // A crash between writing the message and recording it leaves an unmapped copy: adopt it.
                let mut adopted = None;
                if let Some(mid) = message_id_of(&m.mime) {
                    for cand in store.items_by_message_id(aid, &mid).await? {
                        if cand.folder_id == f.tgt_id && cand.size == m.mime.len() as i64 && !self.state.has_target(cand.id).await? {
                            adopted = Some(cand);
                            break;
                        }
                    }
                }
                let item = match adopted {
                    Some(i) => i,
                    None => store.append_message(aid, f.tgt_id, &m.mime, flags, &m.categories, received).await?,
                };
                // Exchange keeps the class of a message (reports, meeting messages, posts, S/MIME ...); the store derives only IPM.Note from MIME.
                if item.item_class != convert::target_class(&m.class) {
                    store.update_message(aid, item.id, ex_store::MessageUpdate { item_class: Some(convert::target_class(&m.class).to_owned()), ..Default::default() }).await?;
                }
                write_mail_props(store, aid, item.id, &m, None).await?;
                self.state.put_item(&ItemRow { src_id: c.id.clone(), folder_src: f.src_id.clone(), tgt_id: item.id, change_key: c.change_key.clone(), kind: "mail".into(), conv_rev: convert::MAIL_REV, ..Default::default() }).await?;
                fr.created += 1;
            }
        }
        fr.bytes += m.mime.len() as u64;
        // The completed flag is kept in the message properties (see `write_mail_props`); the store's flagged bit and
        // exmail's EWS flag rendering know only "flagged", so they still show the message as not flagged.
        if m.flag.status == FlagStatus::Complete {
            let w = "messages flagged as complete keep the complete flag in their properties; exmail's flag bit and EWS rendering know only the flagged state";
            if !self.rep.warnings.iter().any(|x| x == w) {
                self.rep.warnings.push(w.to_owned());
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_pim(
        &mut self,
        f: &FolderRow,
        c: &ItemChange,
        existing: Option<ex_store::Item>,
        class: &str,
        subject: String,
        props: Value,
        keywords: Vec<String>,
        kind: &str,
        fr: &mut FolderReport,
        size: u64,
    ) -> Result<()> {
        let (store, aid) = self.store()?;
        let (store, aid) = (store.clone(), aid);
        let tgt = match existing {
            Some(item) => {
                store.update_props(aid, item.id, &subject, &props).await?;
                store.set_flags(aid, item.id, item.flags, Some(&keywords)).await?;
                fr.updated += 1;
                item.id
            }
            None => {
                let item = store.create_item(aid, f.tgt_id, NewItem { item_class: class.to_owned(), subject, props, flags: Flags::SEEN, keywords }).await?;
                fr.created += 1;
                item.id
            }
        };
        fr.bytes += size;
        // What the repair of a later run needs to know: which conversion wrote the item, and its `modseq` afterwards.
        let (conv_rev, tgt_modseq) = if kind == "calendar" && !self.m.opts.legacy_calendar_conversion {
            (convert::CALENDAR_REV, store.item(aid, tgt).await.map_or(0, |i| i.modseq))
        } else {
            (0, 0)
        };
        self.state.put_item(&ItemRow { src_id: c.id.clone(), folder_src: f.src_id.clone(), tgt_id: tgt, change_key: c.change_key.clone(), kind: kind.to_owned(), conv_rev, tgt_modseq }).await?;
        Ok(())
    }

    /// Exchange moves a mailbox with its old `LegacyExchangeDN` kept as an `x500:` proxy address of the new recipient
    /// (`MailboxMover` / `ProxyAddressPrefix.X500`), so old EX addresses (nickname caches, old messages, meeting
    /// attendees) still reach it. A local account stores them in the `x500_addresses` attribute; an AD-owned value is left alone.
    async fn keep_legacy_dns(&mut self) {
        use ex_store::{Source, attrs::{MAX_X500_VALUE, X500_ADDRESSES}};
        let (Some(store), Some(acct)) = (&self.m.store, &self.acct) else { return };
        if self.own_dns.is_empty() {
            return;
        }
        let existing = store.attrs(acct.id).await.unwrap_or_default().into_iter().find(|a| a.name == X500_ADDRESSES);
        if existing.as_ref().is_some_and(|a| a.source == Source::Ad) {
            return;
        }
        let mut all: Vec<String> = existing.map(|a| a.value.split('\n').filter(|x| !x.is_empty()).map(str::to_owned).collect()).unwrap_or_default();
        for d in &self.own_dns {
            if !all.iter().any(|x| x.eq_ignore_ascii_case(d)) {
                all.push(d.clone());
            }
        }
        // The attribute value is capped (MAX_X500_VALUE): keep what fits.
        let mut value = String::new();
        for d in all {
            if value.len() + d.len() + 1 > MAX_X500_VALUE {
                break;
            }
            if !value.is_empty() {
                value.push('\n');
            }
            value.push_str(&d);
        }
        if let Err(e) = store.set_attr(acct.id, X500_ADDRESSES, &value, Source::Local).await {
            self.rep.warnings.push(format!("the legacyExchangeDN of the source mailbox could not be kept as an x500 address ({e})"));
        }
    }

    /// Resolves a legacy DN to an SMTP address through the source's address book (`ResolveNames`), once per run. A DN
    /// that does not resolve is remembered as itself (it has no `@`).
    async fn resolve_dn(&mut self, dn: &str) {
        let key = dn.to_ascii_lowercase();
        if self.ctx.resolved.contains_key(&key) {
            return;
        }
        let mut found: Vec<String> = Vec::new();
        if let Ok(list) = self.src.resolve(dn).await {
            for r in list.into_iter().filter(|r| r.routing_type.eq_ignore_ascii_case("SMTP") && !r.address.is_empty()) {
                if !found.iter().any(|a| a.eq_ignore_ascii_case(&r.address)) {
                    found.push(r.address);
                }
            }
        }
        // A DN the address book does not know by itself (a group or mailbox whose legacyExchangeDN was rewritten, e.g. an
        // old-style `cn=Accounting`): the name in its last component, taken only when exactly one recipient is called that.
        if found.is_empty()
            && let Some(name) = crate::rules::legacy_dn_name(dn)
            && let Ok(list) = self.src.resolve(&name).await
        {
            let mut hits: Vec<String> = Vec::new();
            for r in list.into_iter().filter(|r| r.routing_type.eq_ignore_ascii_case("SMTP") && !r.address.is_empty()) {
                let local = r.address.split('@').next().unwrap_or_default();
                if (r.display_name.eq_ignore_ascii_case(&name) || local.eq_ignore_ascii_case(&name)) && !hits.iter().any(|a| a.eq_ignore_ascii_case(&r.address)) {
                    hits.push(r.address);
                }
            }
            if hits.len() == 1 {
                found = hits;
            }
        }
        if found.len() > 1 {
            self.ambiguous.insert(key.clone());
        } else if dn.starts_with('/') && found.first().is_some_and(|a| self.ctx.own_addresses.contains(&a.to_ascii_lowercase())) && !self.own_dns.iter().any(|d| d.eq_ignore_ascii_case(dn)) {
            self.own_dns.push(dn.to_owned());
        }
        self.ctx.resolved.insert(key, found.into_iter().next().unwrap_or_else(|| dn.to_owned()));
    }

    /// The zone of the mailbox owner (read once per run, only when an all-day item needs it).
    async fn mailbox_zone(&mut self) -> Option<(String, ex_cal::Zone)> {
        if self.mailbox_zone.is_none() {
            let named = match self.m.opts.calendar_time_zone.clone() {
                Some(z) => Some(z),
                None => match self.src.mailbox_time_zone().await {
                    Ok(z) => z,
                    Err(e) => {
                        self.rep.warnings.push(format!("the time zone of the source mailbox could not be read ({e}); all-day items without a time zone are read in UTC"));
                        None
                    }
                },
            };
            let zone = named.as_deref().and_then(convert::mailbox_zone);
            if let (Some(n), None) = (&named, &zone) {
                self.rep.warnings.push(format!("the time zone of the mailbox ({n}) is not known; all-day items without a time zone are read in UTC"));
            }
            self.mailbox_zone = Some(zone);
        }
        self.mailbox_zone.clone().flatten()
    }

    /// Parses a calendar item and fetches what lives behind it: modified occurrences and attachments.
    async fn build_calendar(&mut self, node: crate::xml::Node) -> Result<CalendarBuild> {
        // Legacy-DN addresses (RoutingType EX) become SMTP through the address book.
        for dn in convert::legacy_addresses(&node) {
            self.resolve_dn(&dn).await;
        }
        let legacy = self.m.opts.legacy_calendar_conversion;
        let mut parsed = convert::parse_calendar(&node, &self.ctx);
        if let (Some(why), false) = (&parsed.time_defect, legacy) {
            return Ok(CalendarBuild::Unusable { subject: parsed.item.subject.clone(), why: why.clone() });
        }
        if !parsed.modified.is_empty() {
            let ids: Vec<&str> = parsed.modified.iter().map(|o| o.id.as_str()).collect();
            let occ = self.src.get_items(Group::Calendar, &ids).await?;
            for (o, res) in parsed.modified.iter().zip(occ) {
                match res {
                    Ok(n) => {
                        self.extra_removed += n.removed_total();
                        for dn in convert::legacy_addresses(&n) {
                            self.ctx.resolved.entry(dn.to_ascii_lowercase()).or_insert_with(|| dn.clone());
                        }
                        let mut exception = convert::parse_exception(&n, o, &self.ctx);
                        // Exchange keeps an occurrence's own attachment collection in its embedded item; the
                        // occurrence's EWS item returns it (the master's ModifiedOccurrences only names the id).
                        let refs = convert::attachments_of(&n);
                        self.fetch_attachments(&refs, &mut exception.attachments, None).await;
                        parsed.item.exceptions.push(exception);
                    }
                    Err(e) if e.is_not_found() => {}
                    Err(e) => return Err(anyhow!("modified occurrence: {e}")),
                }
            }
        }
        let mut atts = std::mem::take(&mut parsed.item.attachments);
        self.fetch_attachments(&parsed.attachments, &mut atts, None).await;
        parsed.item.attachments = atts;
        if !legacy {
            let mailbox = if parsed.item.all_day { self.mailbox_zone().await } else { None };
            let notes = convert::finish_calendar(&mut parsed, mailbox.as_ref());
            self.rep.warnings.extend(notes);
            convert::trim_exceptions(&mut parsed.item);
        }
        let cats = parsed.item.categories.clone();
        let subject = parsed.item.subject.clone();
        Ok(CalendarBuild::Ready { props: CalendarItem::to_props(&parsed.item), subject, cats })
    }

    /// Calendar items of this folder that an older conversion revision wrote are read from the source again and
    /// rewritten, once, unless somebody changed them on the target since the import: that is `modseq` at the time of
    /// the import (recorded since revision 2) or, for what an older version wrote and recorded nothing for, a `modseq`
    /// that still equals the one the item was created with. Items deleted on the target are not created again.
    async fn repair_calendar(&mut self, f: &FolderRow) -> Result<()> {
        if self.dry() || self.m.opts.legacy_calendar_conversion {
            return Ok(());
        }
        let rows = self.state.items_below_rev(&f.src_id, "calendar", convert::CALENDAR_REV).await?;
        if rows.is_empty() {
            return Ok(());
        }
        self.say(format!("  {}: checking {} calendar item(s) written by an older version", f.path, rows.len()));
        for chunk in rows.chunks(25) {
            if self.stopped() {
                return Ok(());
            }
            let ids: Vec<&str> = chunk.iter().map(|r| r.src_id.as_str()).collect();
            let results = match self.src.get_items(Group::Calendar, &ids).await {
                Ok(r) => r,
                Err(e) => {
                    self.rep.calendar_repair.not_repaired.push(format!("{}: {} item(s) could not be read from the source ({e}); the next run tries again", f.path, chunk.len()));
                    continue;
                }
            };
            for (row, res) in chunk.iter().zip(results) {
                if self.stopped() {
                    return Ok(());
                }
                self.repair_one(f, row, res).await?;
                self.tick(0);
            }
        }
        Ok(())
    }

    /// Messages an older version wrote (revision 0) all carry the class `IPM.Note`. The class is read from the source in
    /// metadata batches (no message body is downloaded) and set where the target item still has the default class; the
    /// revision is recorded so a later run does not look again.
    async fn repair_mail_class(&mut self, f: &FolderRow) -> Result<()> {
        if self.dry() {
            return Ok(());
        }
        let rows = self.state.items_below_rev(&f.src_id, "mail", convert::MAIL_REV).await?;
        if rows.is_empty() {
            return Ok(());
        }
        self.say(format!("  {}: reading the message class of {} item(s) written by an older version", f.path, rows.len()));
        let (store, aid) = self.store()?;
        let (store, aid) = (store.clone(), aid);
        for chunk in rows.chunks(100) {
            if self.stopped() {
                return Ok(());
            }
            let ids: Vec<&str> = chunk.iter().map(|r| r.src_id.as_str()).collect();
            let metas = self.meta_each(&ids).await;
            for (row, meta) in chunk.iter().zip(metas) {
                match meta {
                    // Deleted at the source since: the folder sync reports the deletion.
                    Err(e) if e.is_not_found() => {}
                    Err(e) => {
                        let w = format!("{}: the message class of some items could not be read from the source ({e}); the next run tries again", f.path);
                        if !self.rep.warnings.contains(&w) {
                            self.rep.warnings.push(w);
                        }
                    }
                    Ok(n) => {
                        let want = convert::target_class(n.text_of("ItemClass").unwrap_or("IPM.Note")).to_owned();
                        if want != "IPM.Note" {
                            match store.item(aid, row.tgt_id).await {
                                // Only the default class is replaced: somebody may have changed it on the target.
                                Ok(item) if item.item_class == "IPM.Note" && item.blob.is_some() => {
                                    store.update_message(aid, item.id, ex_store::MessageUpdate { item_class: Some(want), ..Default::default() }).await?;
                                    self.rep.class_repaired += 1;
                                }
                                Ok(_) | Err(ex_store::Error::NotFound) => {}
                                Err(e) => return Err(e.into()),
                            }
                        }
                        self.state.put_item(&ItemRow { conv_rev: convert::MAIL_REV, ..row.clone() }).await?;
                    }
                }
                self.tick(0);
            }
        }
        Ok(())
    }

    /// Distribution lists of an older version exist only in the state (`tgt_id` 0) and in `distribution-lists.json`; the
    /// source does not offer them again, so they are fetched here and written as items.
    async fn repair_distlists(&mut self, f: &FolderRow, fr: &mut FolderReport) -> Result<()> {
        if self.dry() {
            return Ok(());
        }
        let rows = self.state.unwritten_distlists(&f.src_id).await?;
        if rows.is_empty() {
            return Ok(());
        }
        self.say(format!("  {}: writing {} distribution list(s) an older version only exported", f.path, rows.len()));
        let changes: Vec<ItemChange> = rows
            .iter()
            .map(|r| ItemChange { kind: ChangeKind::Create, id: r.src_id.clone(), change_key: String::new(), element: "DistributionList".into(), class: "IPM.DistList".into(), size: 0, is_read: None })
            .collect();
        let before = fr.created;
        self.apply_changes(f, &changes, fr).await?;
        self.rep.distlists_repaired += fr.created - before;
        Ok(())
    }

    async fn repair_one(&mut self, f: &FolderRow, row: &ItemRow, res: crate::source::ItemResult) -> Result<()> {
        let node = match res {
            // Deleted at the source since: the folder sync reports the deletion.
            Err(e) if e.is_not_found() => return Ok(()),
            Err(e) => {
                self.rep.calendar_repair.not_repaired.push(format!("{}: item {}: could not be read from the source ({e}); the next run tries again", f.path, short(&row.src_id)));
                return Ok(());
            }
            Ok(n) => n,
        };
        let label = describe_node(&node);
        let change_key = node.c("ItemId").and_then(|i| i.attr("ChangeKey")).map(str::to_owned).unwrap_or_else(|| row.change_key.clone());
        let (store, aid) = self.store()?;
        let (store, aid) = (store.clone(), aid);
        let stamp = |modseq: i64| ItemRow { conv_rev: convert::CALENDAR_REV, tgt_modseq: modseq, change_key: change_key.clone(), ..row.clone() };
        let item = match store.item(aid, row.tgt_id).await {
            Ok(i) => i,
            Err(ex_store::Error::NotFound) => {
                self.rep.calendar_repair.deleted_on_target += 1;
                self.state.put_item(&stamp(0)).await?;
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        // Deleted on the target (the store moves it to Recoverable Items): not brought back by a repair.
        let mut in_dumpster = false;
        for which in [ex_store::DumpsterFolder::Root, ex_store::DumpsterFolder::Deletions, ex_store::DumpsterFolder::Purges, ex_store::DumpsterFolder::Versions] {
            in_dumpster |= store.dumpster_folder(aid, which).await.is_ok_and(|d| d.id == item.folder_id);
        }
        if in_dumpster {
            self.rep.calendar_repair.deleted_on_target += 1;
            self.state.put_item(&stamp(item.modseq)).await?;
            return Ok(());
        }
        let untouched = if row.tgt_modseq > 0 { item.modseq == row.tgt_modseq } else { item.modseq == item.created_modseq };
        if !untouched {
            self.rep.calendar_repair.changed_on_target.push(format!("{}: {label}", f.path));
            self.state.put_item(&stamp(item.modseq)).await?;
            return Ok(());
        }
        match self.build_calendar(node).await? {
            CalendarBuild::Unusable { why, .. } => {
                self.rep.calendar_repair.not_repaired.push(format!("{}: {label}: {why}; the item on the new server is left as it is", f.path));
                self.state.put_item(&stamp(item.modseq)).await?;
            }
            CalendarBuild::Ready { props, subject, cats } => {
                if item.props == props && item.subject == subject {
                    self.rep.calendar_repair.unchanged += 1;
                    self.state.put_item(&stamp(item.modseq)).await?;
                } else {
                    store.update_props(aid, item.id, &subject, &props).await?;
                    store.set_flags(aid, item.id, item.flags, Some(&cats)).await?;
                    self.rep.calendar_repair.repaired += 1;
                    let modseq = store.item(aid, item.id).await.map_or(0, |i| i.modseq);
                    self.state.put_item(&stamp(modseq)).await?;
                }
            }
        }
        Ok(())
    }

    /// Downloads attachments of a non-MIME item into inline attachments; a contact photo goes to `photo`.
    /// Failures become warnings: the item itself is still worth copying.
    async fn fetch_attachments(&mut self, refs: &[convert::AttachmentRef], out: &mut Vec<ex_pim::PimAttachment>, mut photo: Option<&mut Option<String>>) {
        let limit = self.m.opts.max_item_bytes.min(32 * 1024 * 1024);
        let mut want: Vec<&convert::AttachmentRef> = Vec::new();
        for r in refs {
            if r.kind == "ReferenceAttachment" {
                self.rep.warnings.push(format!("attachment {} is a link (not copied)", r.name));
            } else if r.size > limit {
                self.rep.warnings.push(format!("attachment {} ({} bytes) is too large and was not copied", r.name, r.size));
            } else {
                want.push(r);
            }
        }
        for batch in want.chunks(5) {
            let ids: Vec<&str> = batch.iter().map(|r| r.id.as_str()).collect();
            match self.src.get_attachments(&ids).await {
                Ok(results) => {
                    for (r, res) in batch.iter().zip(results) {
                        match res.map_err(|e| e.to_string()).and_then(|n| convert::attachment_data(r, &n)) {
                            Ok(a) => match (&mut photo, r.is_contact_photo) {
                                (Some(p), true) => **p = Some(a.data),
                                _ => out.push(a),
                            },
                            Err(e) => self.rep.warnings.push(format!("attachment {}: {e}", r.name)),
                        }
                    }
                }
                Err(e) => self.rep.warnings.push(format!("attachments could not be fetched: {e}")),
            }
        }
    }

    fn update_distlists(&self, id: &str, list: Option<&convert::DistList>) -> Result<()> {
        if self.dry() {
            return Ok(());
        }
        let path = self.dir.join(self.dl_file);
        let mut all: serde_json::Map<String, Value> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        match list {
            Some(d) => {
                all.insert(id.to_owned(), json!({"name": d.name, "members": d.members.iter().map(|m| json!({"name": m.name, "email": m.email, "routing_type": m.routing_type, "mailbox_type": m.mailbox_type})).collect::<Vec<_>>()}));
            }
            None => {
                all.remove(id);
            }
        }
        std::fs::write(&path, serde_json::to_vec_pretty(&all)?)?;
        Ok(())
    }

    // ------------------------------------------------------------------ inbox rules

    /// Brings the target's Inbox rules in line with the source's: adds, updates and removes the rules this tool
    /// imported earlier (tracked by source `RuleId` in the state), leaves every other rule alone. Rules that cannot be
    /// imported are reported with their reason and stay in `inbox-rules.json`. Returns (importable, reported).
    async fn import_rules(&mut self, rules: &[crate::rules::SourceRule<'_>]) -> (usize, usize) {
        use crate::rules::{Env, fingerprint, map_rule, named_keys, needs_keywords, needs_named};
        use ex_store::{FolderRole, NamedPropKey};
        let mut folders: HashMap<String, i64> = HashMap::new();
        let mut distinguished: HashMap<String, i64> = HashMap::new();
        let mut keywords = None;
        let mut named_ids = [None; 3];
        let dry = self.dry();
        let (m_store, m_aid) = (self.m.store.as_ref(), self.acct.as_ref().map(|a| a.id));
        if let (Some(store), Some(aid)) = (m_store, m_aid) {
            match self.state.folders().await {
                Ok(f) => folders = f.into_iter().map(|f| (f.src_id, f.tgt_id)).collect(),
                Err(e) => {
                    self.rep.errors.push(format!("inbox rules: reading the folder map: {e}"));
                    return (0, rules.len());
                }
            }
            for name in ["inbox", "drafts", "sentitems", "deleteditems", "junkemail", "outbox", "calendar", "contacts", "tasks", "notes", "journal"] {
                if let Some(role) = role_of_distinguished(name)
                    && let Ok(f) = store.folder_by_role(aid, role).await
                {
                    distinguished.insert(name.to_owned(), f.id);
                }
            }
            if needs_keywords(rules) && !dry {
                let key = NamedPropKey::Name { guid: uuid::Uuid::from_u128(0x0002_0329_0000_0000_c000_0000_0000_0046), name: "Keywords".into() };
                keywords = store.named_property_ids(aid, &[key], true).await.ok().and_then(|v| v.into_iter().next().flatten());
            }
            if needs_named(rules) && !dry {
                // FlagRequest, IsReadReceipt, IsSigned: what FlaggedForAction, IsReadReceipt and IsSigned read.
                if let Ok(ids) = store.named_property_ids(aid, &named_keys(), true).await {
                    for (slot, id) in named_ids.iter_mut().zip(ids) {
                        *slot = id;
                    }
                }
            }
        }
        // Rules name recipients by legacy DN (RoutingType EX) when the old organization had them in its address book.
        for dn in crate::rules::legacy_addresses(rules).into_iter().take(500) {
            self.resolve_dn(&dn).await;
        }
        let resolved: HashMap<String, String> = self.ctx.resolved.iter().filter(|(k, v)| v.contains('@') && !self.ambiguous.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        // The reply templates the rules' reply actions name, copied to the target Inbox before the rules are built.
        let templates = self.copy_reply_templates().await;
        let env = Env { folders: &folders, distinguished: &distinguished, keywords, flag_request: named_ids[0], read_receipt: named_ids[1], signed: named_ids[2], dry: dry || self.m.store.is_none(), resolved: &resolved, templates: &templates };
        // Source rules in priority order, each built or with the reason it cannot be imported.
        let mut mapped: Vec<(&crate::rules::SourceRule<'_>, Result<ex_store::RuleRow, String>)> = rules.iter().map(|r| (r, map_rule(r, &env))).collect();
        // The rules EWS cannot express (`IsNotSupported`) are read from their rule messages in the Inbox's associated items.
        let mut notes: Vec<String> = Vec::new();
        if rules.iter().any(|r| r.not_supported) {
            self.import_unsupported_rules(rules, &mut mapped, &mut notes, &folders, keywords, dry, &templates).await;
        }
        let bad = mapped.iter().filter(|(_, m)| m.is_err()).count();
        for (r, m) in &mapped {
            if let Err(why) = m {
                self.rep.warnings.push(format!("inbox rule '{}' not imported: {why} (kept in inbox-rules.json)", r.name));
            }
        }
        self.rep.warnings.extend(notes);
        if dry {
            return (mapped.len() - bad, bad);
        }
        let (Some(store), Some(aid)) = (m_store, m_aid) else { return (0, bad) };

        /// A rule of the target Inbox while the pass works on the list.
        struct Entry {
            row: ex_store::RuleRow,
            /// Written by this pass: (source rule id, fingerprint) to remember once the write succeeded.
            write: Option<(String, String)>,
        }
        let result: Result<(usize, usize, usize)> = async {
            let inbox = store.folder_by_role(aid, FolderRole::Inbox).await?.id;
            let stored = store.rules(aid, inbox).await?;
            let maps = self.state.rule_maps().await?;
            let mut list: Vec<Entry> = stored.iter().cloned().map(|row| Entry { row, write: None }).collect();
            let (mut added, mut updated, mut removed) = (0usize, 0usize, 0usize);
            let mut removes: Vec<i64> = Vec::new();
            let mut gone: Vec<String> = Vec::new();
            // Rules imported earlier that are gone from the source or no longer importable go. Only those.
            for m in &maps {
                if matches!(mapped.iter().find(|(r, _)| r.id == m.src_id), Some((_, Ok(_)))) {
                    continue;
                }
                if let Some(i) = list.iter().position(|e| e.row.id == m.tgt_id) {
                    list.remove(i);
                    removes.push(m.tgt_id);
                    removed += 1;
                }
                gone.push(m.src_id.clone());
            }
            // Where a rule new to the target goes: after the imported rule before it in source order (else first), so the
            // rules the user made on exmail keep their relative order.
            let mut last: Option<usize> = None;
            for (r, built) in &mapped {
                let Ok(row) = built else { continue };
                let fp = fingerprint(row);
                let known = maps.iter().find(|m| m.src_id == r.id);
                let at = known.and_then(|m| list.iter().position(|e| e.row.id == m.tgt_id));
                match (known, at) {
                    // Unchanged on the source: whatever the user did to it on exmail stays.
                    (Some(m), Some(i)) if m.fingerprint == fp => last = Some(i),
                    (Some(_), Some(i)) => {
                        let keep = &list[i].row;
                        let row = ex_store::RuleRow { id: keep.id, folder_id: inbox, sequence: keep.sequence, state: row.state | (keep.state & ex_rules::rule::state::ONLY_WHEN_OOF), ..row.clone() };
                        list[i] = Entry { row, write: Some((r.id.clone(), fp)) };
                        updated += 1;
                        last = Some(i);
                    }
                    // The user removed it on exmail and the source did not change it since: it stays removed.
                    (Some(m), None) if m.fingerprint == fp => {}
                    // New, or changed on the source after the user removed it.
                    _ => {
                        let i = last.map_or(0, |l| l + 1);
                        list.insert(i, Entry { row: ex_store::RuleRow { id: 0, folder_id: inbox, ..row.clone() }, write: Some((r.id.clone(), fp)) });
                        added += 1;
                        last = Some(i);
                    }
                }
            }
            // Sequence numbers from 10 in list order; only changed rows are written.
            let mut upserts: Vec<ex_store::RuleRow> = Vec::new();
            let mut remember: Vec<Option<(String, String)>> = Vec::new();
            for (i, e) in list.iter_mut().enumerate() {
                let seq = 10 + i as i32;
                if e.write.is_some() || e.row.sequence != seq {
                    e.row.sequence = seq;
                    upserts.push(e.row.clone());
                    remember.push(e.write.take());
                }
            }
            if !upserts.is_empty() || !removes.is_empty() {
                let ids = store.apply_rules(aid, inbox, false, &upserts, &removes).await?;
                for (id, w) in ids.into_iter().zip(remember) {
                    if let Some((src_id, fingerprint)) = w {
                        self.state.put_rule_map(&crate::state::RuleMap { src_id, tgt_id: id, fingerprint }).await?;
                    }
                }
            }
            for id in &gone {
                self.state.delete_rule_map(id).await?;
            }
            Ok((added, updated, removed))
        }
        .await;
        match result {
            Ok((a, u, r)) => self.rep.settings.push(format!("{} inbox rule(s) imported ({a} added, {u} updated, {r} removed), {bad} not importable", mapped.len() - bad)),
            Err(e) => self.rep.errors.push(format!("importing the inbox rules: {e}")),
        }
        (mapped.len() - bad, bad)
    }

    /// The reply templates of the source Inbox (`IPM.Note.Rules.ReplyTemplate.Microsoft` and the out-of-office template),
    /// written as associated messages of the target Inbox with the same `PidTagReplyTemplateId`, so that a rule's reply
    /// action can name the copy. A template that is already there (same id, or same class and subject from an earlier run)
    /// is updated in place.
    async fn copy_reply_templates(&mut self) -> crate::rules_fai::Templates {
        use crate::rules_fai::Templates;
        let mut out = Templates::default();
        let list = match self.src.reply_templates().await {
            Ok(l) => l,
            Err(e) => {
                self.rep.warnings.push(format!("the reply templates of the Inbox could not be read ({e}); rules that reply with a template are imported disabled"));
                return out;
            }
        };
        if list.is_empty() {
            return out;
        }
        let writable = self.writable();
        let mut written = 0usize;
        for t in &list {
            let (inbox, item) = match &writable {
                None => (0, 0),
                Some((store, aid)) => match write_template(&self.state, store, *aid, t).await {
                    Ok(v) => v,
                    Err(e) => {
                        self.rep.errors.push(format!("saving the reply template '{}': {e:#}", t.subject));
                        continue;
                    }
                },
            };
            written += 1;
            if let Some(g) = t.guid {
                out.by_guid.insert(g, (inbox, item));
            }
            out.by_src.insert(t.src_id.clone(), (inbox, item, t.guid));
        }
        let verb = if writable.is_some() { "copied" } else { "would be copied" };
        self.rep.settings.push(format!("reply templates of the Inbox: {written} {verb}"));
        out
    }

    /// Fills in the rules `GetInboxRules` marks `IsNotSupported` from the rule messages of the Inbox (see [`crate::rules_fai`]):
    /// their conditions and actions are decoded, folders and named properties are translated to the target's, and the rule
    /// is imported (disabled when exmail's delivery cannot run it). What cannot be decoded keeps a specific reason.
    #[allow(clippy::too_many_arguments)]
    async fn import_unsupported_rules(
        &mut self,
        rules: &[crate::rules::SourceRule<'_>],
        mapped: &mut [(&crate::rules::SourceRule<'_>, Result<ex_store::RuleRow, String>)],
        notes: &mut Vec<String>,
        folders: &HashMap<String, i64>,
        keywords: Option<u16>,
        dry: bool,
        templates: &crate::rules_fai::Templates,
    ) {
        use crate::rules_fai::{FaiEnv, map_message, named_keys, pair};
        let (messages, listed) = match self.src.rule_messages().await {
            Ok(v) => v,
            Err(e) => {
                let w = format!("the rule messages of the Inbox could not be read ({e})");
                for (r, m) in mapped.iter_mut() {
                    if r.not_supported
                        && let Err(why) = m
                    {
                        *why = format!("{why}; {w}");
                    }
                }
                return;
            }
        };
        if !dry && !messages.is_empty() {
            let path = self.dir.join("inbox-rule-messages.json");
            let all: Vec<Value> = messages.iter().map(|m| m.export()).collect();
            match serde_json::to_vec_pretty(&all).map_err(anyhow::Error::from).and_then(|b| std::fs::write(&path, b).map_err(Into::into)) {
                Ok(()) => self.rep.settings.push(format!("{} rule message(s) exported to {}", messages.len(), path.display())),
                Err(e) => self.rep.warnings.push(format!("writing inbox-rule-messages.json: {e}")),
            }
        }
        let wanted: Vec<(usize, &str, i64)> = rules.iter().enumerate().filter(|(_, r)| r.not_supported).map(|(i, r)| (i, r.name.as_str(), r.priority)).collect();
        let paired = pair(&wanted, &messages);
        // Folder ids of the source as bytes: a rule's folder is matched by the counter inside them.
        let folder_ids: Vec<(Vec<u8>, i64)> = folders.iter().filter_map(|(id, row)| B64.decode(id.as_bytes()).ok().map(|b| (b, *row))).collect();
        // The named properties the rules use, in the target mailbox (created there, as a client would).
        let mut named: HashMap<ex_store::NamedPropKey, u16> = HashMap::new();
        if !dry && let (Some(store), Some(aid)) = (self.m.store.as_ref(), self.acct.as_ref().map(|a| a.id)) {
            let mut keys: Vec<ex_store::NamedPropKey> = Vec::new();
            for m in paired.values() {
                if let Ok(d) = m.decode() {
                    for k in named_keys(&d) {
                        if !keys.contains(&k) {
                            keys.push(k);
                        }
                    }
                }
            }
            if !keys.is_empty() {
                match store.named_property_ids(aid, &keys, true).await {
                    Ok(ids) => named.extend(keys.into_iter().zip(ids).filter_map(|(k, id)| id.map(|i| (k, i)))),
                    Err(e) => self.rep.warnings.push(format!("the named properties of the rule messages could not be created on the target: {e}")),
                }
            }
        }
        // Sender and recipient conditions name address book entries by `EX:<legacy DN>` search key: resolve them in the
        // source address book, once per DN.
        let mut dns: Vec<String> = Vec::new();
        for m in paired.values() {
            if let Ok(d) = m.decode() {
                dns.extend(crate::rules_fai::search_key_dns(&d));
            }
        }
        dns.sort();
        dns.dedup();
        for dn in dns.into_iter().take(500) {
            self.resolve_dn(&dn).await;
        }
        let addresses: HashMap<String, String> = self.ctx.resolved.iter().filter(|(k, v)| v.contains('@') && !self.ambiguous.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        // Distribution lists the conditions name ("sender is a member of"): the source's list, resolved to an address, is the
        // target's list of that address (or alias); the rule then carries the target list's entry id.
        let mut groups: HashMap<String, Vec<u8>> = HashMap::new();
        if let Some(store) = self.m.store.as_ref() {
            let mut by_address: HashMap<String, (String, i32)> = HashMap::new();
            for g in store.groups().await.unwrap_or_default() {
                let kind = if g.is_dynamic() && !g.room_list { 3 } else { 1 }; // display type: DT_AGENT (dynamic) or DT_DISTLIST
                for a in g.address.iter().cloned().chain(store.group_aliases(g.id).await.unwrap_or_default()) {
                    by_address.entry(a.to_ascii_lowercase()).or_insert((a, kind));
                }
            }
            for (dn, smtp) in &addresses {
                if let Some((a, kind)) = by_address.get(&smtp.to_ascii_lowercase()) {
                    groups.insert(dn.clone(), ex_rules::ids::address_book_entry_id_typed(&ex_core::ids::legacy_dn(a), *kind));
                }
            }
        }
        let fenv = FaiEnv { folders: &folder_ids, named: &named, keywords, dry, addresses: &addresses, groups: &groups, templates };
        for (i, (r, m)) in mapped.iter_mut().enumerate() {
            if !r.not_supported {
                continue;
            }
            let base = m.as_ref().err().cloned().unwrap_or_default();
            *m = match paired.get(&i) {
                Some(msg) => match map_message(msg, &fenv) {
                    Ok(done) => {
                        if let Some(n) = done.note {
                            notes.push(format!("inbox rule '{}' (made by a client; EWS cannot express it): {n}", r.name));
                        }
                        Ok(done.row)
                    }
                    Err(e) => Err(format!("a rule EWS cannot express (IsNotSupported), read from its rule message: {e}")),
                },
                None => Err(format!("{base}; its rule message was not found ({listed} associated item(s) of the Inbox listed, {} of them rule messages)", messages.len())),
            };
        }
    }

    // ------------------------------------------------------------------ settings

    async fn settings(&mut self) {
        let addr = self.mb.source.clone();
        match self.src.oof(&addr).await {
            Ok(n) => {
                let oof = convert::parse_oof(&n);
                let desc = format!("out-of-office {:?}", oof.state);
                if self.dry() {
                    self.rep.settings.push(format!("{desc} (would copy)"));
                } else if let Ok((store, aid)) = self.store() {
                    let mut o: Oof = oof;
                    match o.save(store, aid).await {
                        Ok(()) => self.rep.settings.push(format!("{desc} copied")),
                        Err(e) => self.rep.errors.push(format!("saving the out-of-office setting: {e}")),
                    }
                }
            }
            Err(e) => self.rep.warnings.push(format!("out-of-office settings not copied: {e}")),
        }
        match self.src.inbox_rules(&addr).await {
            Ok(n) => {
                let rules = crate::rules::source_rules(&n);
                let count = rules.len();
                if self.dry() {
                    let (ok, bad) = self.import_rules(&rules).await;
                    self.rep.settings.push(format!("{count} inbox rule(s): {ok} would be imported, {bad} reported"));
                } else {
                    let path = self.dir.join("inbox-rules.json");
                    match std::fs::write(&path, serde_json::to_vec_pretty(&convert::node_json(&n)).unwrap_or_default()) {
                        Ok(()) => self.rep.settings.push(format!("{count} inbox rule(s) exported to {}", path.display())),
                        Err(e) => self.rep.warnings.push(format!("writing inbox-rules.json: {e}")),
                    }
                    self.import_rules(&rules).await;
                }
                if n.find("OutlookRuleBlobExists").is_some_and(|b| b.trimmed().eq_ignore_ascii_case("true")) {
                    self.rep.warnings.push(
                        "the source mailbox has Outlook's own rule cache (an IPM.RuleOrganizer item in the Inbox); rules that only exist there, on the client, are not migrated (rules the server holds, client-side ones included, are read from their rule messages)".into(),
                    );
                }
            }
            Err(e) => self.rep.warnings.push(format!("inbox rules not imported: {e}")),
        }
        match self.src.category_list().await {
            Ok(Some(xml)) => {
                if self.dry() {
                    self.rep.settings.push("category list (would copy)".into());
                } else if let Ok((store, aid)) = self.store() {
                    match store.set_config(aid, "categories", Some(&Value::String(xml))).await {
                        Ok(()) => self.rep.settings.push("category list copied (account config \"categories\", raw XML)".into()),
                        Err(e) => self.rep.errors.push(format!("saving the category list: {e}")),
                    }
                }
            }
            Ok(None) => self.rep.settings.push("no category list on the source".into()),
            Err(e) => self.rep.warnings.push(format!("category list not copied: {e}")),
        }
        // Permissions first: the delegates' folder levels are folder ACLs.
        self.copy_permissions().await;
        self.copy_delegates().await;
        self.copy_junk().await;
        self.copy_owa_options().await;
        self.copy_views().await;
        self.copy_photo().await;
    }
}

/// The target trustee an SMTP address of the source stands for: a mailbox or a group by exact address or alias (the source's
/// addresses are the target's aliases), never by display name. `None` when the target has nobody by that address (yet).
async fn target_trustee(store: &Store, address: &str) -> Option<ex_store::Trustee> {
    let a = address.trim();
    for cand in [a.to_owned(), a.to_ascii_lowercase()] {
        if let Ok(Some(acct)) = store.account_by_address(&cand).await {
            return Some(ex_store::Trustee::Account(acct.id));
        }
        if let Ok(Some(g)) = store.group_by_address(&cand).await {
            return Some(ex_store::Trustee::Group(g.id));
        }
    }
    None
}

/// Entries of the junk e-mail lists exmail takes.
// Not empty, at most `MaxEntrySize` (512) characters, an SMTP address or a domain
// with a leading `@` (`IsValidFormat`: `user` + the value must be an address).
fn junk_entry_ok(s: &str) -> bool {
    let domain_ok = |d: &str| {
        !d.is_empty() && d.len() <= 255 && d.split('.').all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_alphanumeric() || c == '-'))
    };
    let address_ok = |a: &str| a.split_once('@').is_some_and(|(l, d)| !l.is_empty() && l.len() <= 64 && !l.chars().any(|c| c.is_whitespace() || c.is_control() || c == '@') && domain_ok(d));
    !s.is_empty() && s.chars().count() <= 512 && (address_ok(s) || s.starts_with('@') && address_ok(&format!("user{s}")) || domain_ok(s))
}

const MAX_TRUSTED: usize = 1024;
const MAX_BLOCKED: usize = 65535;

/// Permissions, delegates, junk e-mail lists and the OWA options: what the source holds about the mailbox besides items.
impl Run<'_> {
    fn writable(&self) -> Option<(Store, i64)> {
        if self.dry() {
            return None;
        }
        self.store().ok().map(|(s, a)| (s.clone(), a))
    }

    /// Folder ACLs (`GetFolder` `folder:PermissionSet`) of every migrated folder, written with `set_folder_ace`. A target
    /// entry for a mailbox or group the source's ACL no longer lists is removed (revoked access must not survive the copy);
    /// entries for users the target does not have yet are reported and done at a later pass.
    async fn copy_permissions(&mut self) {
        use crate::mailbox_settings::SrcTrustee;
        use ex_store::Trustee;
        let rows = match self.state.folders().await {
            Ok(r) => r,
            Err(e) => {
                self.rep.errors.push(format!("folder permissions: reading the folder map: {e}"));
                return;
            }
        };
        let target = self.writable();
        let (mut entries, mut folders, mut changed, mut removed, mut failed) = (0usize, 0usize, 0usize, 0usize, 0usize);
        let mut first_error: Option<String> = None;
        let mut unresolved: std::collections::BTreeSet<String> = Default::default();
        for chunk in rows.chunks(20) {
            if self.stopped() {
                return;
            }
            let ids: Vec<&str> = chunk.iter().map(|r| r.src_id.as_str()).collect();
            let results = match self.src.folder_permissions(&ids).await {
                Ok(r) => r,
                Err(e) => {
                    self.rep.warnings.push(format!("folder permissions not copied: {e}"));
                    return;
                }
            };
            for (row, res) in chunk.iter().zip(results) {
                let acl = match res {
                    Ok(Some(a)) => a,
                    Ok(None) => continue,
                    Err(e) => {
                        failed += 1;
                        first_error.get_or_insert_with(|| format!("{}: {e}", row.path));
                        continue;
                    }
                };
                folders += 1;
                entries += acl.len();
                let Some((store, aid)) = &target else { continue };
                let calendar = row.class.to_ascii_lowercase().starts_with("ipf.appointment");
                let mut desired: Vec<(Trustee, u32)> = Vec::new();
                for ace in acl {
                    let t = match &ace.trustee {
                        SrcTrustee::Default => Some(Trustee::Default),
                        SrcTrustee::Anonymous => Some(Trustee::Anonymous),
                        SrcTrustee::Address(a) => {
                            let t = target_trustee(store, a).await;
                            if t.is_none() {
                                unresolved.insert(a.clone());
                            }
                            t
                        }
                        SrcTrustee::Unknown(n) => {
                            unresolved.insert(format!("{n} (no SMTP address)"));
                            None
                        }
                    };
                    match t {
                        // The owner needs no entry.
                        Some(Trustee::Account(id)) if id == *aid => {}
                        Some(t) if !desired.iter().any(|(d, _)| *d == t) => desired.push((t, ace.rights)),
                        _ => {}
                    }
                }
                let current = match store.folder_acl(row.tgt_id).await {
                    Ok(c) => c,
                    Err(e) => {
                        failed += 1;
                        first_error.get_or_insert_with(|| format!("{}: {e}", row.path));
                        continue;
                    }
                };
                for (t, r) in &desired {
                    let have = current.iter().find(|c| c.trustee == *t).map(|c| c.rights);
                    // No entry and nothing to grant is the same as the entry (a calendar's Default entry is the exception: no entry
                    // reads as free/busy time).
                    let same = have == Some(*r) || (have.is_none() && *r == 0 && !(calendar && *t == Trustee::Default));
                    if same {
                        continue;
                    }
                    match store.set_folder_ace(row.tgt_id, *t, *r).await {
                        Ok(()) => changed += 1,
                        Err(e) => {
                            failed += 1;
                            first_error.get_or_insert_with(|| format!("{}: {e}", row.path));
                        }
                    }
                }
                for c in &current {
                    if matches!(c.trustee, Trustee::Account(_) | Trustee::Group(_)) && !desired.iter().any(|(t, _)| *t == c.trustee) {
                        match store.remove_folder_ace(row.tgt_id, c.trustee).await {
                            Ok(()) => removed += 1,
                            Err(e) => {
                                failed += 1;
                                first_error.get_or_insert_with(|| format!("{}: {e}", row.path));
                            }
                        }
                    }
                }
            }
        }
        let verb = if target.is_some() { format!("{changed} written, {removed} removed") } else { "would copy".to_owned() };
        self.rep.settings.push(format!("folder permissions: {entries} entr(ies) on {folders} folder(s) read, {verb}"));
        if !unresolved.is_empty() {
            let list: Vec<&str> = unresolved.iter().map(String::as_str).take(20).collect();
            self.rep.warnings.push(format!(
                "folder permissions for {} user(s) the target does not have were not copied ({}{}); migrate those mailboxes (the old address is kept as an alias) and run again",
                unresolved.len(),
                list.join(", "),
                if unresolved.len() > list.len() { ", ..." } else { "" }
            ));
        }
        if failed > 0 {
            self.rep.warnings.push(format!("folder permissions: {failed} folder(s) or entr(ies) failed, the first: {}", first_error.unwrap_or_default()));
        }
    }

    /// The delegate list (`GetDelegate`: the delegates, their view-private and meeting-copy flags, the meeting request rule)
    /// as exmail's `delegates` setting, and the delegates' right to send on behalf (`publicDelegates`), as `AddDelegate` writes
    /// them. The folder permission levels of the delegates are the ACLs of the default folders, copied by [`Self::copy_permissions`].
    async fn copy_delegates(&mut self) {
        use ex_store::{Trustee, mailbox_rights};
        let addr = self.mb.source.clone();
        let d = match self.src.delegates(&addr).await {
            Ok(d) => d,
            Err(e) => {
                self.rep.warnings.push(format!("delegates not copied: {e}"));
                return;
            }
        };
        let Some((store, aid)) = self.writable() else {
            self.rep.settings.push(format!("{} delegate(s) (would copy)", d.users.len()));
            return;
        };
        let prior = store.get_config(aid, "delegates").await.ok().flatten();
        let prior_ids: Vec<i64> = prior.as_ref().and_then(|p| p["users"].as_array()).map(|a| a.iter().filter_map(|u| u["id"].as_i64()).collect()).unwrap_or_default();
        let mut users: Vec<(i64, bool, bool)> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        for u in &d.users {
            match target_trustee(&store, &u.address).await {
                Some(Trustee::Account(id)) if id != aid => {
                    if !users.iter().any(|(i, _, _)| *i == id) {
                        users.push((id, u.view_private, u.copies));
                    }
                }
                Some(Trustee::Account(_)) => {}
                _ => missing.push(u.address.clone()),
            }
        }
        if users.is_empty() && prior.is_none() && d.rule.is_none() {
            self.rep.settings.push(if d.users.is_empty() { "no delegates on the source".into() } else { "no delegate could be matched to a target mailbox".into() });
        } else {
            let rule = d.rule.as_deref().filter(|r| crate::mailbox_settings::valid_delivery_rule(r)).map(str::to_owned).or_else(|| prior.as_ref().and_then(|p| p["rule"].as_str().map(str::to_owned))).unwrap_or_else(|| "DelegatesOnly".to_owned());
            let list: Vec<Value> = users.iter().map(|(id, vp, c)| json!({"id": id, "view_private": vp, "copies": c})).collect();
            let value = json!({"rule": rule, "users": list});
            match store.set_config(aid, "delegates", Some(&value)).await {
                Ok(()) => self.rep.settings.push(format!("{} delegate(s) copied", users.len())),
                Err(e) => {
                    self.rep.errors.push(format!("saving the delegates: {e}"));
                    return;
                }
            }
            for (id, _, _) in &users {
                if let Err(e) = store.grant_mailbox_rights(aid, Trustee::Account(*id), mailbox_rights::SEND_ON_BEHALF, None).await {
                    self.rep.warnings.push(format!("delegates: send on behalf for a delegate could not be granted: {e}"));
                }
            }
            // A delegate the source no longer lists loses the right it was given with the delegate entry.
            for id in prior_ids.into_iter().filter(|i| !users.iter().any(|(u, _, _)| u == i)) {
                if let Err(e) = store.revoke_mailbox_rights(aid, Trustee::Account(id), mailbox_rights::SEND_ON_BEHALF).await
                    && !matches!(e, ex_store::Error::NotFound)
                {
                    self.rep.warnings.push(format!("delegates: send on behalf could not be revoked: {e}"));
                }
            }
        }
        if !missing.is_empty() {
            self.rep.warnings.push(format!("delegates the target does not have were not copied ({}); migrate those mailboxes and run again", missing.join(", ")));
        }
        for s in &d.skipped {
            self.rep.warnings.push(format!("delegate not copied: {s}"));
        }
    }

    /// The junk e-mail lists (safe senders, safe recipients, blocked senders; "safe lists only"; contacts trusted) out of the
    /// condition of the `Junk E-mail Rule` message in the Inbox's associated items, into exmail's `junk_email` setting.
    async fn copy_junk(&mut self) {
        use crate::mailbox_settings::{junk_setting, parse_junk_condition};
        let (messages, _) = match self.src.rule_messages().await {
            Ok(v) => v,
            Err(e) => {
                self.rep.warnings.push(format!("junk e-mail lists not copied: the Inbox's rule messages could not be read ({e})"));
                return;
            }
        };
        let Some(m) = messages.iter().find(|m| m.is_junk_rule()) else {
            self.rep.settings.push("no junk e-mail rule on the source (no safe or blocked sender lists)".into());
            return;
        };
        if m.ext_condition_oversize {
            self.rep.warnings.push(format!("junk e-mail lists not copied: the rule's condition is larger than {} KiB", crate::rules_fai::MAX_BLOB / 1024));
            return;
        }
        let lists = match m.decode_condition().and_then(|c| parse_junk_condition(&c)) {
            Ok(l) => l,
            Err(e) => {
                self.rep.warnings.push(format!("junk e-mail lists not copied: the rule could not be read ({e})"));
                return;
            }
        };
        let (mut lists, mut dropped) = (lists, 0usize);
        for (list, max) in [(&mut lists.blocked, MAX_BLOCKED), (&mut lists.trusted_senders, MAX_TRUSTED), (&mut lists.trusted_recipients, MAX_TRUSTED)] {
            let before = list.len();
            list.retain(|e| junk_entry_ok(e));
            list.truncate(max);
            dropped += before - list.len();
        }
        let threshold_lists_only = m.junk_threshold == Some(i32::MIN);
        lists.trusted_lists_only |= threshold_lists_only;
        let enabled = m.state & ex_rules::rule::state::ENABLED != 0;
        let contacts = m.junk_include_contacts.is_some_and(|v| v > 0);
        let desc = format!("junk e-mail lists: {} blocked, {} safe senders, {} safe recipients", lists.blocked.len(), lists.trusted_senders.len(), lists.trusted_recipients.len());
        let Some((store, aid)) = self.writable() else {
            self.rep.settings.push(format!("{desc} (would copy)"));
            return;
        };
        let mut cur = match store.get_config(aid, "junk_email").await {
            Ok(Some(Value::Object(o))) => o,
            _ => Default::default(),
        };
        if let Value::Object(new) = junk_setting(&lists, enabled, contacts) {
            cur.extend(new);
        }
        match store.set_config(aid, "junk_email", Some(&Value::Object(cur))).await {
            Ok(()) => self.rep.settings.push(format!("{desc} copied")),
            Err(e) => self.rep.errors.push(format!("saving the junk e-mail lists: {e}")),
        }
        if dropped > 0 {
            self.rep.warnings.push(format!("junk e-mail lists: {dropped} entr(ies) were not valid or over the limit and were left out"));
        }
    }

    /// The OWA options (`OWA.UserOptions` of the root folder, which holds the signature, the compose font and the formats) as
    /// the configuration EWS serves and OWA's mail options read; the working
    /// hours of the Calendar (`WorkHours`).
    async fn copy_owa_options(&mut self) {
        use crate::mailbox_settings::{merge_dictionary, parse_dictionary};
        let found = match self.src.user_configuration("OWA.UserOptions", "root", "Dictionary").await {
            Ok(f) => f,
            Err(e) => {
                self.rep.warnings.push(format!("OWA options (signature, compose font, formats) not copied: {e}"));
                None
            }
        };
        match found {
            None => self.rep.settings.push("no OWA options (OWA.UserOptions) on the source".into()),
            Some(msg) => {
                let (dict, bad) = parse_dictionary(&msg);
                let desc = format!("OWA options: {} entr(ies) (the favorite folders hold the source's folder ids and stay behind)", dict.len());
                if bad > 0 {
                    self.rep.warnings.push(format!("OWA options: {bad} entr(ies) of an unknown type or too large were left out"));
                }
                if let Some((store, aid)) = self.writable() {
                    let res: Result<()> = async {
                        let root = store.folder_by_role(aid, FolderRole::Root).await?;
                        let key = format!("userconfig.{}.OWA.UserOptions", root.id);
                        let cfg = merge_dictionary(store.get_config(aid, &key).await?, &dict);
                        store.set_config(aid, &key, Some(&cfg)).await?;
                        Ok(())
                    }
                    .await;
                    match res {
                        Ok(()) => self.rep.settings.push(format!("{desc} copied")),
                        Err(e) => self.rep.errors.push(format!("saving the OWA options: {e}")),
                    }
                } else {
                    self.rep.settings.push(format!("{desc} (would copy)"));
                }
            }
        }
        match self.src.user_configuration("WorkHours", "calendar", "XmlData").await {
            Ok(Some(msg)) => {
                let xml = msg.find("XmlData").and_then(|d| B64.decode(d.trimmed().as_bytes()).ok());
                match xml.as_deref().and_then(ex_store::WorkingHours::parse_xml) {
                    Some(w) => {
                        if let Some((store, aid)) = self.writable() {
                            match store.set_working_hours(aid, &w).await {
                                Ok(()) => self.rep.settings.push("working hours copied".into()),
                                Err(e) => self.rep.errors.push(format!("saving the working hours: {e}")),
                            }
                        } else {
                            self.rep.settings.push("working hours (would copy)".into());
                        }
                    }
                    None => self.rep.warnings.push("working hours not copied: the source's WorkHours configuration is not a document exmail reads".into()),
                }
            }
            Ok(None) => {}
            Err(e) => self.rep.warnings.push(format!("working hours not copied: {e}")),
        }
    }
}

/// A stand-in for items that exist only in the state (distribution lists).
fn ex_store_item_placeholder(r: &ItemRow) -> ex_store::Item {
    ex_store::Item {
        id: r.tgt_id,
        account_id: 0,
        folder_id: 0,
        uid: 0,
        item_class: String::new(),
        subject: String::new(),
        from_addr: String::new(),
        to_addrs: String::new(),
        message_id: None,
        sent_at: None,
        received_at: chrono::Utc::now(),
        size: 0,
        flags: Flags(0),
        keywords: Vec::new(),
        blob: None,
        props: Value::Null,
        modseq: 0,
        created_modseq: 0,
        conv_id: None,
        conv_index: None,
    }
}

/// What identifies an item for the user: subject, and the start (calendar items) or the received time.
pub fn describe_node(n: &crate::xml::Node) -> String {
    let subject = n.text_of("Subject").unwrap_or("no subject");
    let (label, when) = match (n.text_of("Start"), n.text_of("DateTimeReceived")) {
        (Some(s), _) => ("starts ", Some(s)),
        (None, Some(r)) => ("received ", Some(r)),
        _ => ("", None),
    };
    let subject: String = subject.chars().take(80).collect();
    match when {
        Some(w) => format!("\"{subject}\", {label}{}", w.replace('T', " ").chars().take(16).collect::<String>()),
        None => format!("\"{subject}\""),
    }
}

/// Whether `--exclude-folder` names this folder or one of its parents.
fn excluded_by(path: &str, exclude: &[String]) -> bool {
    let p = path.to_ascii_lowercase();
    exclude.iter().any(|e| {
        let e = e.trim_matches('/').to_ascii_lowercase();
        p == e || p.starts_with(&format!("{e}/"))
    })
}

fn short(id: &str) -> String {
    if id.len() > 24 { format!("...{}", &id[id.len() - 20..]) } else { id.to_owned() }
}

/// Type-level reminder that the shared model types are what get written.
#[allow(dead_code)]
fn _model_types(_: &Contact, _: &Task, _: &Note) {}

pub fn b64(data: &[u8]) -> String {
    B64.encode(data)
}

/// Folder views, other associated messages and the user photo (see `views.rs`).
impl Run<'_> {
    /// The associated messages of every migrated folder, of Common Views and of the mailbox root, written as associated
    /// messages of the same class. Messages deleted on the source are deleted from the target (tracked by source item id).
    async fn copy_views(&mut self) {
        use crate::views::{FolderAssoc, FolderRef, NAMED_VIEW};
        let folders = match self.state.folders().await {
            Ok(f) => f,
            Err(e) => {
                self.rep.warnings.push(format!("folder views not copied: reading the folder map: {e}"));
                return;
            }
        };
        let writable = self.writable();
        let (mut views, mut view_folders, mut others, mut other_folders, mut removed, mut failed) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        let mut first_error: Option<String> = None;
        let mut bare: std::collections::BTreeMap<String, usize> = Default::default();
        // (label, key of the source folder in the state, target folder, what the source listed)
        type Work = (String, String, Option<i64>, Result<FolderAssoc, crate::ews::EwsError>);
        let mut work: Vec<Work> = Vec::new();
        for f in &folders {
            if self.stopped() {
                return;
            }
            let r = self.src.folder_assoc(FolderRef::Id(&f.src_id)).await;
            work.push((f.path.clone(), f.src_id.clone(), Some(f.tgt_id), r));
        }
        match self.src.common_views_folder().await {
            Ok(Some(id)) => {
                let target = match &writable {
                    Some((store, aid)) => store.special_folder(*aid, "commonviews").await.ok().map(|f| f.id),
                    None => Some(0),
                };
                let r = self.src.folder_assoc(FolderRef::Id(&id)).await;
                work.push(("Common Views".into(), id, target, r));
            }
            Ok(None) => {}
            Err(e) => {
                failed += 1;
                first_error.get_or_insert(format!("Common Views: {e}"));
            }
        }
        // The mailbox root holds the `IPM.Configuration.*` messages of the mailbox (the configuration folder).
        let target = match &writable {
            Some((store, aid)) => store.folder_by_role(*aid, FolderRole::Root).await.ok().map(|f| f.id),
            None => Some(0),
        };
        let r = self.src.folder_assoc(FolderRef::Distinguished("root")).await;
        work.push(("mailbox root".into(), "root".into(), target, r));
        let scanned: Vec<String> = work.iter().map(|w| w.1.clone()).collect();
        for (path, key, target, res) in work {
            let fa = match res {
                Ok(fa) => fa,
                Err(e) => {
                    failed += 1;
                    first_error.get_or_insert(format!("{path}: {e}"));
                    continue;
                }
            };
            let n_views = fa.messages.iter().filter(|m| m.class.to_ascii_lowercase().starts_with(NAMED_VIEW)).count();
            for m in fa.messages.iter().filter(|m| m.props.is_empty()) {
                *bare.entry(m.class.clone()).or_default() += 1;
            }
            if n_views > 0 {
                view_folders += 1;
            }
            if fa.messages.len() > n_views {
                other_folders += 1;
            }
            views += n_views;
            others += fa.messages.len() - n_views;
            if fa.capped {
                self.rep.warnings.push(format!("{path}: more associated messages than are listed; deletions on the source are not applied to this folder"));
            }
            let (Some((store, aid)), Some(target)) = (&writable, target) else { continue };
            match write_assoc(&self.state, store, *aid, target, &key, &fa).await {
                Ok(n) => removed += n,
                Err(e) => self.rep.errors.push(format!("{path}: saving the associated messages: {e}")),
            }
        }
        // Rows of folders that are gone from the source.
        if writable.is_some()
            && failed == 0
            && let Ok(rows) = self.state.fai_maps().await
        {
            for r in rows.iter().filter(|r| !scanned.contains(&r.folder_src)) {
                let _ = self.state.delete_fai_map(&r.src_id).await;
            }
        }
        let verb = if writable.is_some() { " copied" } else { " (would copy)" };
        if views > 0 {
            self.rep.settings.push(format!("folder views: {views} view(s) in {view_folders} folder(s){verb}"));
        } else if failed == 0 {
            self.rep.settings.push("no folder views on the source".into());
        }
        if others > 0 {
            self.rep.settings.push(format!("other associated messages: {others} message(s) in {other_folders} folder(s){verb}"));
        }
        if removed > 0 {
            self.rep.settings.push(format!("associated messages deleted on the source and removed from the target: {removed}"));
        }
        if failed > 0 {
            self.rep.warnings.push(format!("associated messages: {failed} folder(s) could not be read ({})", first_error.unwrap_or_default()));
        }
        if !bare.is_empty() {
            let total: usize = bare.values().sum();
            let list: Vec<String> = bare.iter().take(8).map(|(c, n)| format!("{c} x{n}")).collect();
            self.rep.warnings.push(format!(
                "{total} associated message(s) were copied with class and subject only (EWS cannot read their properties): {}{}",
                list.join(", "),
                if bare.len() > 8 { ", ..." } else { "" }
            ));
        }
    }

    /// The mailbox photo (`GetUserPhoto`, each size), written as the `IPM.UserPhoto` associated message of the mailbox root.
    async fn copy_photo(&mut self) {
        use crate::views::PHOTO_SIZES;
        let addr = self.mb.source.clone();
        let mut photos: Vec<(&'static str, Vec<u8>)> = Vec::new();
        // The thumbprint of the photo (one for all sizes: the ETag of `GetUserPhoto`).
        let mut thumbprint: Option<i32> = None;
        for size in PHOTO_SIZES {
            match self.src.user_photo(&addr, size).await {
                Ok(Some(p)) if p.data.len() <= MAX_PHOTO => {
                    thumbprint = thumbprint.or(p.thumbprint);
                    photos.push((size, p.data));
                }
                Ok(Some(p)) => self.rep.warnings.push(format!("user photo {size}: {} bytes are over the limit of {MAX_PHOTO} and were left out", p.data.len())),
                // The user has no photo at all (the largest size is the one every upload has).
                Ok(None) if photos.is_empty() && size == PHOTO_SIZES[0] => {
                    self.rep.settings.push("no user photo on the source".into());
                    if let Some((store, aid)) = self.writable()
                        && let Err(e) = store.set_config(aid, PHOTO_CACHE_ID_KEY, None).await
                    {
                        self.rep.errors.push(format!("saving the user photo cache id: {e}"));
                    }
                    return;
                }
                Ok(None) => {}
                Err(e) => {
                    self.rep.warnings.push(format!("user photo not copied: {e}"));
                    return;
                }
            }
        }
        if photos.is_empty() {
            return;
        }
        let desc = format!("user photo ({} size(s))", photos.len());
        let Some((store, aid)) = self.writable() else {
            self.rep.settings.push(format!("{desc} (would copy)"));
            return;
        };
        match write_photo(&store, aid, &photos).await {
            Ok(()) => self.rep.settings.push(format!("{desc} copied")),
            Err(e) => {
                self.rep.errors.push(format!("saving the user photo: {e}"));
                return;
            }
        }
        if let Some(t) = thumbprint
            && let Err(e) = store.set_config(aid, PHOTO_CACHE_ID_KEY, Some(&json!(t))).await
        {
            self.rep.errors.push(format!("saving the user photo cache id: {e}"));
        }
    }
}

/// The account setting that holds the mailbox property `UserPhotoCacheId` (PidTag 0x7C1A0003, the photo thumbprint as a
/// signed 32-bit integer; the ETag of `GetUserPhoto` is `"` + its `X8` form + `"`). Absent when the mailbox has no photo.
pub const PHOTO_CACHE_ID_KEY: &str = "user_photo_cache_id";

/// The largest photo kept per size (Exchange's own limit for an uploaded photo is 4 MB).
const MAX_PHOTO: usize = 8 << 20;

/// Writes the associated messages of one source folder into its target folder and returns how many target messages were
/// removed. A message is paired with its target by the source item id kept in the state; an untracked target message of
/// the same class and subject (a copy of an earlier version of the tool, or one the target provisioned) is adopted. Tracked
/// messages the source no longer lists are deleted (unless the listing was cut short).
async fn write_assoc(state: &crate::state::State, store: &Store, aid: i64, folder: i64, key: &str, fa: &crate::views::FolderAssoc) -> Result<usize> {
    use crate::state::FaiMap;
    use crate::views::{ASSOC_PROPS, PropVal};
    use ex_rules::props::PropValue;
    use ex_store::{MessageUpdate, NewMessage};
    let existing = store.items_filtered(aid, folder, Some(true)).await?;
    let tracked: Vec<FaiMap> = state.fai_maps().await?.into_iter().filter(|r| r.folder_src == key).collect();
    let mut claimed: std::collections::HashSet<i64> = tracked.iter().map(|r| r.tgt_id).filter(|t| existing.iter().any(|i| i.id == *t)).collect();
    for m in &fa.messages {
        let fp = m.fingerprint();
        let row = tracked.iter().find(|r| r.src_id == m.src_id);
        let paired = row.and_then(|r| existing.iter().find(|i| i.id == r.tgt_id));
        let adopted = if paired.is_none() {
            existing.iter().find(|i| !claimed.contains(&i.id) && i.item_class.eq_ignore_ascii_case(&m.class) && i.subject == m.subject)
        } else {
            None
        };
        let blobs: Vec<PropBlob> = m
            .props
            .iter()
            .map(|(id, v)| {
                prop_blob(
                    *id,
                    match v {
                        PropVal::Binary(b) => PropValue::Binary(b.clone()),
                        PropVal::Text(t) => PropValue::Unicode(t.clone()),
                        PropVal::Int(i) => PropValue::I32(*i),
                    },
                )
            })
            .collect();
        let tgt_id = match paired.or(adopted) {
            Some(item) => {
                claimed.insert(item.id);
                if paired.is_some() && row.is_some_and(|r| r.fingerprint == fp) {
                    // Unchanged on the source since it was written.
                } else {
                    let old = store.item_overlay(aid, item.id).await?;
                    let has = |id: u16| old.iter().any(|p| (p.tag >> 16) as u16 == id);
                    let delete: Vec<u16> = ASSOC_PROPS.iter().map(|(id, _)| *id).filter(|id| has(*id) && !blobs.iter().any(|b| (b.tag >> 16) as u16 == *id)).collect();
                    let subject = (item.subject != m.subject).then(|| m.subject.clone());
                    if !blobs.iter().all(|b| old.contains(b)) || !delete.is_empty() || subject.is_some() {
                        store.update_message(aid, item.id, MessageUpdate { subject, overlay_set: blobs, overlay_delete: delete, ..Default::default() }).await?;
                    }
                }
                item.id
            }
            None => {
                let it = store
                    .create_message(aid, folder, NewMessage { item_class: m.class.clone(), subject: m.subject.clone(), associated: true, overlay: blobs, ..Default::default() })
                    .await?;
                claimed.insert(it.id);
                it.id
            }
        };
        state.put_fai_map(&FaiMap { src_id: m.src_id.clone(), folder_src: key.to_owned(), tgt_id, fingerprint: fp }).await?;
    }
    let mut removed = 0;
    if !fa.capped {
        for r in tracked.iter().filter(|r| !fa.listed.contains(&r.src_id)) {
            // The source no longer has it: remove the copy.
            if existing.iter().any(|i| i.id == r.tgt_id) {
                store.delete_message(aid, r.tgt_id).await?;
                removed += 1;
            }
            state.delete_fai_map(&r.src_id).await?;
        }
    }
    Ok(removed)
}

/// Writes one reply template as an associated message of the target Inbox and returns (Inbox row, message row). It is
/// stored as the MIME message the delivery's reply reads (subject, recipients, text body) with the template id as its
/// property 0x65C2.
async fn write_template(state: &crate::state::State, store: &Store, aid: i64, t: &crate::rules_fai::ReplyTemplate) -> Result<(i64, i64)> {
    use ex_store::{MessageUpdate, NewMessage};
    let inbox = store.folder_by_role(aid, FolderRole::Inbox).await?.id;
    let mime = t.mime();
    let id_blob = t.guid.map(|g| prop_blob(0x65C2, ex_rules::props::PropValue::Binary(g.to_bytes_le().to_vec())));
    let existing = store.items_filtered(aid, inbox, Some(true)).await?;
    let mut found = None;
    for i in existing.iter().filter(|i| i.item_class.eq_ignore_ascii_case(&t.class)) {
        // An earlier run's bare shell (an associated message copied without MIME) cannot take the template's MIME in
        // place (`update_message` refuses a message without content): it is replaced below.
        if i.blob.is_none() {
            let old = store.item_overlay(aid, i.id).await?;
            let has_id = old.iter().any(|p| (p.tag >> 16) as u16 == 0x65C2);
            if !has_id && i.subject == t.subject {
                for r in state.fai_maps().await?.into_iter().filter(|r| r.tgt_id == i.id) {
                    state.delete_fai_map(&r.src_id).await?;
                }
                store.delete_message(aid, i.id).await?;
            }
            continue;
        }
        let old = store.item_overlay(aid, i.id).await?;
        let same_id = id_blob.as_ref().is_some_and(|b| old.contains(b));
        let has_id = old.iter().any(|p| (p.tag >> 16) as u16 == 0x65C2);
        if same_id || (!has_id && i.subject == t.subject) {
            found = Some(i);
            break;
        }
    }
    let row = match found {
        Some(i) => {
            let old = store.item_overlay(aid, i.id).await?;
            let current = match &i.blob {
                Some(_) => store.item_content(i).await.ok(),
                None => None,
            };
            let id_ok = id_blob.as_ref().is_none_or(|b| old.contains(b));
            if current.as_deref() != Some(mime.as_slice()) || !id_ok || i.subject != t.subject {
                store
                    .update_message(aid, i.id, MessageUpdate { subject: Some(t.subject.clone()), raw: Some(mime), overlay_set: id_blob.into_iter().collect(), ..Default::default() })
                    .await?;
            }
            i.id
        }
        None => store.create_message(aid, inbox, NewMessage { item_class: t.class.clone(), subject: t.subject.clone(), associated: true, raw: Some(mime), overlay: id_blob.into_iter().collect(), ..Default::default() }).await?.id,
    };
    // An earlier run copied the template as a bare shell tracked with the other associated messages: that record would
    // delete this message when the source stops listing the shell.
    for r in state.fai_maps().await?.into_iter().filter(|r| r.tgt_id == row) {
        state.delete_fai_map(&r.src_id).await?;
    }
    Ok((inbox, row))
}

/// The `IPM.UserPhoto` message of the mailbox root with one `UserPhotoHR<size>` property per size.
async fn write_photo(store: &Store, aid: i64, photos: &[(&'static str, Vec<u8>)]) -> Result<()> {
    use ex_rules::props::PropValue;
    use ex_store::{MessageUpdate, NewMessage};
    let root = store.folder_by_role(aid, FolderRole::Root).await?.id;
    let keys: Vec<NamedPropKey> = crate::views::PHOTO_SIZES.iter().map(|s| NamedPropKey::Name { guid: PSETID_COMMON, name: format!("UserPhoto{s}") }).collect();
    let ids = store.named_property_ids(aid, &keys, true).await?;
    let mut blobs: Vec<PropBlob> = Vec::new();
    let mut unused: Vec<u16> = Vec::new();
    for (size, id) in crate::views::PHOTO_SIZES.iter().zip(ids) {
        let Some(id) = id else { continue };
        match photos.iter().find(|(s, _)| s == size) {
            Some((_, b)) => blobs.push(prop_blob(id, PropValue::Binary(b.clone()))),
            None => unused.push(id),
        }
    }
    let existing = store.items_filtered(aid, root, Some(true)).await?.into_iter().find(|i| i.item_class.eq_ignore_ascii_case("IPM.UserPhoto"));
    match existing {
        Some(item) => {
            let old = store.item_overlay(aid, item.id).await?;
            let delete: Vec<u16> = unused.into_iter().filter(|id| old.iter().any(|p| (p.tag >> 16) as u16 == *id)).collect();
            if !blobs.iter().all(|b| old.contains(b)) || !delete.is_empty() {
                store.update_message(aid, item.id, MessageUpdate { overlay_set: blobs, overlay_delete: delete, ..Default::default() }).await?;
            }
        }
        None => {
            store.create_message(aid, root, NewMessage { item_class: "IPM.UserPhoto".into(), associated: true, overlay: blobs, ..Default::default() }).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn junk_entries_follow_junk_email_collection() {
        for ok in ["a@b.test", "@evil.test", "evil.test"] {
            assert!(junk_entry_ok(ok), "{ok}");
        }
        let long = format!("{}@b.test", "a".repeat(510));
        for bad in ["", "a b@c.test", "@", "a@", "@@x.test", "x@-b.test", long.as_str()] {
            assert!(!junk_entry_ok(bad), "{bad}");
        }
    }

    #[test]
    fn message_id_scan_survives_multibyte_header_lines() {
        // Byte 11 of these header lines falls inside a multibyte character.
        let raw = "Subject: caf\u{e9}\u{e9}\u{e9}\r\nX-A: abcdefghi\u{1f600}\r\n\u{feff}\u{4e2d}\u{6587}\u{4e2d}\u{6587}\r\nMessage-ID: <a@b>\r\n\r\nbody";
        assert_eq!(message_id_of(raw.as_bytes()).as_deref(), Some("a@b"));
    }

    fn change(id: &str, size: i64) -> ItemChange {
        ItemChange { kind: ChangeKind::Create, id: id.into(), change_key: "k".into(), element: "Message".into(), class: "IPM.Note".into(), size, is_read: None }
    }

    fn folder(name: &str, class: &str, hidden: bool) -> SrcFolder {
        SrcFolder { id: format!("id-{name}"), name: name.into(), class: class.into(), hidden, ..Default::default() }
    }

    #[test]
    fn chunking_respects_count_and_bytes() {
        let cs: Vec<ItemChange> = [10, 10, 10, 100, 5, 5].iter().enumerate().map(|(i, s)| change(&i.to_string(), *s)).collect();
        let refs: Vec<&ItemChange> = cs.iter().collect();
        let b = chunk(&refs, 2, 1000);
        assert_eq!(b.iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 2, 2]);
        let b = chunk(&refs, 25, 30);
        assert_eq!(b.iter().map(|b| b.iter().map(|c| c.id.as_str()).collect::<Vec<_>>()).collect::<Vec<_>>(), vec![vec!["0", "1", "2"], vec!["3"], vec!["4", "5"]]);
        assert!(chunk(&[], 5, 5).is_empty());
    }

    #[test]
    fn system_folders_are_skipped() {
        let sys: HashSet<String> = ["id-Sync Issues".to_owned()].into();
        let none: Vec<String> = Vec::new();
        assert!(skip_reason(&folder("Inbox", "IPF.Note", false), "Inbox", &sys, &none).is_none());
        assert!(skip_reason(&folder("Projects", "IPF.Appointment", false), "Projects", &sys, &none).is_none());
        assert!(skip_reason(&folder("Sync Issues", "IPF.Note", false), "Sync Issues", &sys, &none).is_some());
        assert!(skip_reason(&folder("Recipient Cache", "IPF.Contact.RecipientCache", false), "Contacts/Recipient Cache", &sys, &none).is_some());
        assert!(skip_reason(&folder("Yammer Root", "IPF.Note", false), "Yammer Root", &sys, &none).is_some());
        // The name only matters at the top level.
        assert!(skip_reason(&folder("Files", "IPF.Note", false), "Inbox/Files", &sys, &none).is_none());
        assert!(skip_reason(&folder("x", "IPF.Note", true), "x", &sys, &none).is_some());
        let search = SrcFolder { search: true, ..folder("Unread mail", "IPF.Note", false) };
        assert!(skip_reason(&search, "Unread mail", &sys, &none).unwrap().contains("search folder"));
        assert!(skip_reason(&folder("Plain contacts", "IPF.Contact", false), "Plain contacts", &sys, &none).is_none());
        let ex = vec!["Inbox/Old".to_owned()];
        assert!(skip_reason(&folder("Old", "IPF.Note", false), "inbox/old", &sys, &ex).is_some());
        assert!(skip_reason(&folder("Deep", "IPF.Note", false), "Inbox/Old/Deep", &sys, &ex).is_some());
        assert!(skip_reason(&folder("Older", "IPF.Note", false), "Inbox/Older", &sys, &ex).is_none());
    }

    #[test]
    fn message_ids_and_state_dirs() {
        assert_eq!(message_id_of(b"Subject: x\r\nMessage-ID: <abc@x>\r\n\r\nbody Message-ID: <no>").as_deref(), Some("abc@x"));
        assert_eq!(message_id_of(b"Message-Id:\r\n <folded@x>\r\n\r\n").as_deref(), Some("folded@x"));
        assert_eq!(message_id_of(b"Subject: x\r\n\r\nMessage-ID: <body@x>"), None);
        assert_eq!(mailbox_dir(Path::new("/s"), "A b/c@x.test"), PathBuf::from("/s/A_b_c@x.test"));
    }
}
