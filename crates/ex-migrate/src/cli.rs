//! Command line: `exmail-migrate`.

use crate::{
    ews::{EwsClient, Throttle},
    migrate::{MailboxSpec, Migrator, Options, Report},
    progress::{Progress, ProgressMode},
    source::Source,
    transport::{AuthMode, Credentials, TlsBackend, TlsOptions, Transport, TransportConfig},
    publicfolders::PublicFolderMap,
    users, verify,
};
use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand};
use ex_core::Config;
use ex_store::{Store, StoreOptions};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Parser, Debug)]
#[command(name = "exmail-migrate", version, about = "Copies mailboxes from Exchange 2013/2016/2019 (EWS) into an exmail data directory. Read-only on the source.")]
pub struct Cli {
    #[command(flatten)]
    pub common: Common,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Args, Debug, Clone)]
pub struct Common {
    /// exmail configuration file (data_dir and storage options are taken from it).
    #[arg(short = 'c', long, global = true, env = "EXMAIL_CONFIG")]
    pub config: Option<PathBuf>,
    /// exmail data directory (overrides `data_dir` of the configuration file).
    #[arg(long, global = true)]
    pub data_dir: Option<PathBuf>,
    /// Where the per-mailbox state (sync states, id maps, exported rules) is kept. Keep it between passes.
    #[arg(long, global = true, default_value = "migrate-state")]
    pub state_dir: PathBuf,
    /// EWS endpoint of the source, e.g. https://mail.example.com/EWS/Exchange.asmx
    #[arg(long, global = true, env = "EXMAIL_MIGRATE_EWS_URL")]
    pub ews_url: Option<String>,
    /// Admin account that impersonates the mailboxes (`DOMAIN\user` or `user@domain`).
    #[arg(long, global = true, env = "EXMAIL_MIGRATE_USER")]
    pub admin_user: Option<String>,
    /// File holding the admin password (first line). Alternatively set EXMAIL_MIGRATE_PASSWORD.
    #[arg(long, global = true)]
    pub admin_password_file: Option<PathBuf>,
    /// Authentication scheme (default: probe, NTLM preferred).
    #[arg(long, global = true, value_enum, default_value = "auto")]
    pub auth: AuthMode,
    /// Do not verify the server's TLS certificate (lab / self-signed only).
    #[arg(long, global = true)]
    pub insecure: bool,
    /// TLS implementation: `auto` tries rustls and falls back to OpenSSL for old servers (TLS 1.2 with CBC suites only,
    /// e.g. Exchange 2016 on Windows Server 2012 R2); `rustls` or `openssl` force one.
    #[arg(long, global = true, value_enum, default_value = "auto")]
    pub tls_backend: TlsBackend,
    /// With OpenSSL: also accept TLS 1.0/1.1 (very old servers only).
    #[arg(long, global = true)]
    pub allow_tls10: bool,
    /// Extra CA certificate(s), PEM, to trust.
    #[arg(long, global = true)]
    pub ca_file: Option<PathBuf>,
    /// Log in as each user (credentials from the CSV columns source_user, source_password) instead of impersonating.
    #[arg(long, global = true)]
    pub per_user: bool,
    /// CSV of mailboxes: source,target,display_name,aliases (see the admin guide).
    #[arg(long, global = true)]
    pub users: Option<PathBuf>,
    /// A mailbox `source@old[=target@new]`; repeatable. Combines with --users.
    #[arg(long = "mailbox", global = true)]
    pub mailboxes: Vec<String>,
    /// Only these mailboxes of the list (by source or target address); repeatable.
    #[arg(long = "only", global = true)]
    pub only: Vec<String>,
    /// Minimum pause between EWS requests in milliseconds (be gentle on a busy server).
    #[arg(long, global = true, default_value_t = 0)]
    pub throttle_ms: u64,
    /// Per-request timeout in seconds.
    #[arg(long, global = true, default_value_t = 300)]
    pub timeout_secs: u64,
    /// Less output (implies `--progress none`).
    #[arg(long, short = 'q', global = true)]
    pub quiet: bool,
    /// Progress display on stderr while copying: `auto` = a status line updated in place on a terminal, a plain line
    /// every 30 seconds otherwise; `plain` = plain lines always; `none` = nothing.
    #[arg(long, global = true, value_enum, default_value = "auto")]
    pub progress: ProgressMode,
    /// Seconds between plain progress lines (tests).
    #[arg(long, global = true, hide = true)]
    pub progress_interval_ms: Option<u64>,
}

/// `--synchronous`: how hard the target store works to survive a power failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum SyncChoice {
    /// fsync every message and every commit (the exmail default; safest, slowest).
    Full,
    /// No fsync per message: much faster for a bulk import.
    Normal,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Copy mailboxes (first pass or incremental pass).
    Migrate(MigrateArgs),
    /// Rebuild the lost state of a mailbox that was copied before (without copying or changing anything in the target), so the next `migrate` pass copies only what is new.
    Adopt(AdoptArgs),
    /// Compare folder counts and sample items between source and target.
    Verify(VerifyArgs),
    /// Search the address book and print a users CSV to start from.
    ListMailboxes(ListArgs),
    /// Copy public folder subtrees into existing shared mailboxes (first pass or incremental pass), or verify the copy.
    PublicFolders(PublicFolderArgs),
}

#[derive(Args, Debug)]
pub struct PublicFolderArgs {
    /// `\Jobs=jobs@example.com`: copy this public folder (with its subfolders) into that existing mailbox; repeatable. The
    /// subfolders become top-level folders of the target; the folder's own items go to the folder of its class (IPF.Note:
    /// Inbox, IPF.Contact: Contacts, IPF.Appointment: Calendar, IPF.Task: Tasks, other: a folder with its name).
    #[arg(long = "map", required_unless_present = "pf_maps")]
    pub maps: Vec<String>,
    /// `\CRM_Contacts`: copy this public folder (with its subfolders, items and client permissions) to the same path of
    /// exmail's public folders (the public folder mailbox of `New-Mailbox -PublicFolder`); repeatable. May be mixed with
    /// `--map` in one run. Permissions of users and groups that do not exist in exmail yet are listed and copied by a later pass.
    #[arg(long = "pf-map", required_unless_present = "maps")]
    pub pf_maps: Vec<String>,
    /// Compare the copy with the source instead of copying (like `verify`).
    #[arg(long)]
    pub verify: bool,
    /// Items to compare per folder (with --verify).
    #[arg(long, default_value_t = 5)]
    pub sample: usize,
    /// Only count what would be copied; writes nothing (no state, no report files).
    #[arg(long)]
    pub dry_run: bool,
    /// Folder path as listed (`Jobs/Old`) not to copy, with its subfolders; repeatable.
    #[arg(long = "exclude-folder")]
    pub exclude_folders: Vec<String>,
    /// Do not read the folder permissions and write no permission / address report.
    #[arg(long)]
    pub no_permission_report: bool,
    /// Where the permission / address reports are written (default: `<state-dir>/public-folders`).
    #[arg(long)]
    pub report_dir: Option<PathBuf>,
    /// SMTP address of the public folder mailbox (header `X-AnchorMailbox`): routes the requests to the server that holds it.
    /// Autodiscover answers it as the setting `PublicFolderInformation`.
    #[arg(long = "pf-mailbox")]
    pub pf_mailbox: Option<String>,
    /// ExchangeGuid of the public folder mailbox (header `X-PublicFolderMailbox`): which public folder mailbox EWS reads from.
    /// Needed when the account has no default public folder mailbox (`Get-Mailbox -PublicFolder | fl ExchangeGuid`).
    #[arg(long = "pf-mailbox-guid")]
    pub pf_mailbox_guid: Option<String>,
    /// Read the public folders as this mailbox user (EWS `ExchangeImpersonation` with the admin account's
    /// ApplicationImpersonation right) instead of as the admin account itself. Exchange 2016 opens the public folder mailbox only
    /// for an account that has a mailbox (an admin account without one gets `ErrorNoPublicFolderReplicaAvailable`, or
    /// `ErrorInternalServerTransientError` "Cannot open mailbox" with `--pf-mailbox-guid`); the folders are then read with that
    /// user's public folder rights, so pick a user with Reviewer (and Owner, for the permission report) on the mapped folders.
    #[arg(long = "pf-as")]
    pub pf_as: Option<String>,
    /// Skip items larger than this many MiB.
    #[arg(long, default_value_t = 150)]
    pub max_item_mb: u64,
    /// Changes per SyncFolderItems request.
    #[arg(long, default_value_t = 100)]
    pub sync_batch: u32,
    /// Durability of the target store for this run (default: `[storage] synchronous` of the configuration).
    #[arg(long, value_enum)]
    pub synchronous: Option<SyncChoice>,
}

#[derive(Args, Debug)]
pub struct MigrateArgs {
    /// Only count what would be copied; writes nothing (no accounts, no state).
    #[arg(long)]
    pub dry_run: bool,
    /// Folder path (e.g. `Inbox/Archive 2019`) not to copy, with its subfolders; repeatable.
    #[arg(long = "exclude-folder")]
    pub exclude_folders: Vec<String>,
    /// Do not copy out-of-office settings and category lists, do not import or export inbox rules.
    #[arg(long)]
    pub skip_settings: bool,
    /// Do not copy the In-Place Archive (by default it is copied, when the mailbox has one, into the folder "Online Archive").
    #[arg(long)]
    pub no_archive: bool,
    /// Skip items larger than this many MiB.
    #[arg(long, default_value_t = 150)]
    pub max_item_mb: u64,
    /// File of `address<TAB>password` lines: passwords for new accounts (default: none, set later with `exmail user passwd`).
    #[arg(long)]
    pub password_file: Option<PathBuf>,
    /// Only add alias addresses in these domains; repeatable (default: all).
    #[arg(long = "alias-domain")]
    pub alias_domains: Vec<String>,
    /// Windows time zone id of the mailbox owner (`Pacific Standard Time`) for all-day events whose source names no time
    /// zone (default: the `timezone` option of the source mailbox).
    #[arg(long = "time-zone")]
    pub time_zone: Option<String>,
    /// Changes per SyncFolderItems request.
    #[arg(long, default_value_t = 100)]
    pub sync_batch: u32,
    /// Durability of the target store for this run (default: `[storage] synchronous` of the configuration).
    #[arg(long, value_enum)]
    pub synchronous: Option<SyncChoice>,
}

#[derive(Args, Debug)]
pub struct AdoptArgs {
    /// Only report per folder what would be adopted (source items, matched, to copy, target-only); writes nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Replace a state that exists for the mailbox (the old files are kept as `*.bak-<time>`). Without it adoption refuses.
    #[arg(long)]
    pub force: bool,
    /// Folder path (e.g. `Inbox/Archive 2019`) not to adopt, with its subfolders; repeatable. Use the same as in the passes.
    #[arg(long = "exclude-folder")]
    pub exclude_folders: Vec<String>,
    /// Do not pair inbox rules and associated messages (use the same flag as in the passes).
    #[arg(long)]
    pub skip_settings: bool,
    /// Do not adopt the In-Place Archive (use the same flag as in the passes).
    #[arg(long)]
    pub no_archive: bool,
    /// Changes per SyncFolderItems request.
    #[arg(long, default_value_t = 100)]
    pub sync_batch: u32,
}

#[derive(Args, Debug)]
pub struct VerifyArgs {
    /// Items to compare per folder.
    #[arg(long, default_value_t = 5)]
    pub sample: usize,
}

#[derive(Args, Debug)]
pub struct ListArgs {
    /// Name or address prefix to search (repeatable; default: every letter and digit).
    #[arg(long = "query")]
    pub queries: Vec<String>,
}

fn read_secret(path: &PathBuf) -> Result<String> {
    let t = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(t.lines().next().unwrap_or_default().trim_end_matches('\r').to_owned())
}

/// Builds the source clients: one shared connection for impersonation, one per user otherwise.
pub struct SourceFactory {
    common: Common,
    admin: Option<Arc<Transport>>,
}

impl SourceFactory {
    pub fn new(common: &Common) -> Result<Self> {
        let admin = if common.per_user {
            None
        } else {
            let url = common.ews_url.clone().ok_or_else(|| anyhow!("--ews-url is required"))?;
            let user = common.admin_user.clone().ok_or_else(|| anyhow!("--admin-user is required (or use --per-user)"))?;
            let password = match (&common.admin_password_file, std::env::var("EXMAIL_MIGRATE_PASSWORD")) {
                (Some(f), _) => read_secret(f)?,
                (None, Ok(p)) => p,
                _ => bail!("the admin password is required: --admin-password-file or EXMAIL_MIGRATE_PASSWORD"),
            };
            Some(Arc::new(Transport::new(Self::transport_config(common, url, Credentials { user, password }))?.with_tls(Self::tls_options(common))?))
        };
        Ok(Self { common: common.clone(), admin })
    }

    fn tls_options(common: &Common) -> TlsOptions {
        TlsOptions { backend: common.tls_backend, allow_tls10: common.allow_tls10 }
    }

    fn transport_config(common: &Common, url: String, creds: Credentials) -> TransportConfig {
        TransportConfig { url, auth: common.auth, creds, insecure: common.insecure, ca_file: common.ca_file.clone(), timeout: Duration::from_secs(common.timeout_secs) }
    }

    fn throttle(&self) -> Throttle {
        Throttle { min_interval: Duration::from_millis(self.common.throttle_ms), ..Default::default() }
    }

    /// A client for the address book (admin credentials, no impersonation).
    pub fn admin_client(&self) -> Result<EwsClient> {
        Ok(EwsClient::new(self.admin.clone().ok_or_else(|| anyhow!("this command needs --admin-user"))?, None, self.throttle()))
    }

    /// The public folder source: the admin account as itself (no impersonation: public folders are not in a mailbox), with the
    /// routing headers of the public folder mailbox when given.
    pub fn public_folder_source(&self, anchor: Option<&str>, guid: Option<&str>, as_user: Option<&str>) -> Result<Source> {
        if self.common.per_user {
            bail!("public folders are read with the admin account: --per-user is not supported here");
        }
        let url = self.common.ews_url.clone().ok_or_else(|| anyhow!("--ews-url is required"))?;
        let user = self.common.admin_user.clone().ok_or_else(|| anyhow!("--admin-user is required"))?;
        let password = match (&self.common.admin_password_file, std::env::var("EXMAIL_MIGRATE_PASSWORD")) {
            (Some(f), _) => read_secret(f)?,
            (None, Ok(p)) => p,
            _ => bail!("the admin password is required: --admin-password-file or EXMAIL_MIGRATE_PASSWORD"),
        };
        let mut headers = Vec::new();
        if let Some(a) = anchor.filter(|a| !a.is_empty()) {
            headers.push(("X-AnchorMailbox".to_owned(), a.to_owned()));
        }
        if let Some(g) = guid.filter(|g| !g.is_empty()) {
            if uuid::Uuid::parse_str(g.trim_matches(['{', '}'])).is_err() {
                bail!("--pf-mailbox-guid '{g}' is not a GUID");
            }
            headers.push(("X-PublicFolderMailbox".to_owned(), g.trim_matches(['{', '}']).to_owned()));
        }
        let t = Transport::new(Self::transport_config(&self.common, url, Credentials { user, password }))?.with_tls(Self::tls_options(&self.common))?.with_headers(headers);
        let as_user = as_user.map(str::trim).filter(|u| !u.is_empty()).map(str::to_owned);
        Ok(Source::new(EwsClient::new(Arc::new(t), as_user, self.throttle())))
    }

    pub fn source_for(&self, mb: &MailboxSpec) -> Result<Source> {
        let client = match &self.admin {
            Some(t) => EwsClient::new(t.clone(), Some(mb.source.clone()), self.throttle()),
            None => {
                let url = self.common.ews_url.clone().ok_or_else(|| anyhow!("--ews-url is required"))?;
                let user = mb.source_user.clone().ok_or_else(|| anyhow!("{}: --per-user needs a source_user column in the CSV", mb.source))?;
                let password = mb.source_password.clone().ok_or_else(|| anyhow!("{}: --per-user needs a source_password column in the CSV", mb.source))?;
                let t = Arc::new(Transport::new(Self::transport_config(&self.common, url, Credentials { user, password }))?.with_tls(Self::tls_options(&self.common))?);
                EwsClient::new(t, None, self.throttle())
            }
        };
        Ok(Source::new(client))
    }
}

pub fn load_mailboxes(common: &Common) -> Result<Vec<MailboxSpec>> {
    let mut list = Vec::new();
    if let Some(p) = &common.users {
        list.extend(users::parse_users_csv(&std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?)?);
    }
    for m in &common.mailboxes {
        list.push(users::parse_mailbox_arg(m)?);
    }
    if !common.only.is_empty() {
        list.retain(|m| common.only.iter().any(|o| o.eq_ignore_ascii_case(&m.source) || o.eq_ignore_ascii_case(&m.target)));
    }
    Ok(list)
}

pub fn target_config(common: &Common) -> Result<(PathBuf, StoreOptions)> {
    let config = match &common.config {
        Some(p) => Some(Config::from_toml(&std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?).map_err(|e| anyhow!("{}: {e}", p.display()))?),
        None => None,
    };
    let data_dir = match (&common.data_dir, &config) {
        (Some(d), _) => d.clone(),
        (None, Some(c)) => c.data_dir.clone(),
        (None, None) => bail!("give the exmail configuration (-c exmail.toml) or --data-dir"),
    };
    let compression = match config.as_ref().map(|c| (c.storage.compression, c.storage.zstd_level)) {
        Some((ex_core::config::CompressionSetting::Zstd, level)) => ex_store::Compression::Zstd(level.clamp(1, 19)),
        _ => ex_store::Compression::None,
    };
    let durability = match config.as_ref().map(|c| c.storage.synchronous) {
        Some(ex_core::config::SynchronousSetting::Normal) => ex_store::Durability::Normal,
        _ => ex_store::Durability::Full,
    };
    Ok((data_dir, StoreOptions { compression, durability, ..Default::default() }))
}

pub async fn run(cli: Cli) -> Result<i32> {
    let common = cli.common;
    match cli.command {
        Command::Migrate(a) => migrate(&common, a).await,
        Command::Adopt(a) => adopt_cmd(&common, a).await,
        Command::Verify(a) => verify_cmd(&common, a).await,
        Command::ListMailboxes(a) => list_mailboxes(&common, a).await,
        Command::PublicFolders(a) => public_folders(&common, a).await,
    }
}

async fn migrate(common: &Common, a: MigrateArgs) -> Result<i32> {
    let mut mailboxes = load_mailboxes(common)?;
    if mailboxes.is_empty() {
        bail!("no mailboxes: give --users file.csv and/or --mailbox source[=target]");
    }
    if let Some(f) = &a.password_file {
        let pws = users::parse_password_file(&std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?)?;
        for m in &mut mailboxes {
            m.password = pws.iter().find(|(addr, _)| addr.eq_ignore_ascii_case(&m.target) || addr.eq_ignore_ascii_case(&m.source)).map(|(_, p)| p.clone());
        }
    }
    let (data_dir, mut store_opts) = target_config(common)?;
    match a.synchronous {
        Some(SyncChoice::Full) => store_opts.durability = ex_store::Durability::Full,
        Some(SyncChoice::Normal) => store_opts.durability = ex_store::Durability::Normal,
        None => {}
    }
    if !a.dry_run && !common.quiet {
        let how = if a.synchronous.is_some() { "--synchronous" } else { "from the configuration" };
        match store_opts.durability {
            ex_store::Durability::Full => {
                eprintln!("store durability: full ({how}): every message is fsynced");
                eprintln!(
                    "  hint: --synchronous normal is much faster for an import. Risk: a power failure during the import can lose the items copied in its last seconds; running the import again copies them again."
                );
            }
            ex_store::Durability::Normal => eprintln!("store durability: normal ({how}): messages are not fsynced one by one"),
        }
    }
    let store_opts_durability = store_opts.durability;
    let store = if a.dry_run && !data_dir.join("store.db").exists() { None } else { Some(Store::open_with(&data_dir, store_opts).await.with_context(|| format!("opening the exmail data directory {}", data_dir.display()))?) };
    let factory = SourceFactory::new(common)?;
    let cancel = Arc::new(AtomicBool::new(false));
    install_signal_handlers(cancel.clone());
    let progress = Progress::new(common.progress, common.quiet, common.progress_interval_ms.map(Duration::from_millis));
    let opts = Options {
        dry_run: a.dry_run,
        exclude_folders: a.exclude_folders,
        skip_settings: a.skip_settings,
        archive: !a.no_archive,
        max_item_bytes: a.max_item_mb << 20,
        sync_batch: a.sync_batch.clamp(10, 512),
        state_dir: common.state_dir.clone(),
        alias_domains: a.alias_domains,
        calendar_time_zone: a.time_zone,
        quiet: common.quiet,
        cancel: cancel.clone(),
        progress: progress.clone(),
        durability: store_opts_durability,
        ..Default::default()
    };
    let migrator = Migrator::new(store, opts);
    let ticker = progress.start();
    let mut reports: Vec<Report> = Vec::new();
    let mut interrupted = false;
    for mb in &mailboxes {
        if cancel.load(Ordering::Relaxed) {
            interrupted = true;
            break;
        }
        progress.line(&format!("migrating {} -> {}{}", mb.source, mb.target, if a.dry_run { " (dry run)" } else { "" }));
        let rep = match factory.source_for(mb) {
            Ok(src) => migrator.migrate_mailbox(&src, mb).await,
            Err(e) => Report { source: mb.source.clone(), target: mb.target.clone(), errors: vec![format!("{e:#}")], ..Default::default() },
        };
        // The status line goes before the result lines are printed.
        progress.clear();
        rep.print();
        interrupted |= rep.interrupted;
        reports.push(rep);
    }
    drop(ticker);
    let bad = reports.iter().filter(|r| !r.ok()).count();
    println!("\n{} mailbox(es): {} ok, {} with errors", reports.len(), reports.len() - bad, bad);
    let copied: u64 = reports.iter().map(|r| r.totals().created + r.totals().updated).sum();
    let failed: u64 = reports.iter().map(|r| r.failed_items).sum();
    if failed > 0 {
        println!(
            "items: {copied} copied in this run, {failed} failed. Run the same command again to retry the {failed} failed item(s); items already copied are not copied again."
        );
    } else if bad > 0 {
        println!("items: {copied} copied in this run; no single item failed, see the ERROR lines above.");
    }
    if interrupted {
        let left = mailboxes.len() - reports.len();
        println!("interrupted: stopped early{}; the copy so far is kept. Run the same command again to continue.", if left > 0 { format!(" ({left} mailbox(es) not started)") } else { String::new() });
        return Ok(130);
    }
    Ok(i32::from(bad > 0))
}

async fn adopt_cmd(common: &Common, a: AdoptArgs) -> Result<i32> {
    let mailboxes = load_mailboxes(common)?;
    if mailboxes.is_empty() {
        bail!("no mailboxes: give --users file.csv and/or --mailbox source[=target]");
    }
    let (data_dir, store_opts) = target_config(common)?;
    if !data_dir.join("store.db").exists() {
        bail!("{} has no store.db: there is no copy to adopt", data_dir.display());
    }
    let durability = store_opts.durability;
    let store = Store::open_with(&data_dir, store_opts).await.with_context(|| format!("opening the exmail data directory {}", data_dir.display()))?;
    let factory = SourceFactory::new(common)?;
    let cancel = Arc::new(AtomicBool::new(false));
    install_signal_handlers(cancel.clone());
    let progress = Progress::new(common.progress, common.quiet, common.progress_interval_ms.map(Duration::from_millis));
    let opts = Options {
        dry_run: a.dry_run,
        force: a.force,
        exclude_folders: a.exclude_folders,
        skip_settings: a.skip_settings,
        archive: !a.no_archive,
        sync_batch: a.sync_batch.clamp(10, 512),
        state_dir: common.state_dir.clone(),
        quiet: common.quiet,
        cancel: cancel.clone(),
        progress: progress.clone(),
        durability,
        ..Default::default()
    };
    let migrator = Migrator::new(Some(store), opts);
    let ticker = progress.start();
    let mut bad = 0;
    for mb in &mailboxes {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress.line(&format!("adopting {} -> {}{}", mb.source, mb.target, if a.dry_run { " (dry run)" } else { "" }));
        let rep = match factory.source_for(mb) {
            Ok(src) => migrator.adopt_mailbox(&src, mb).await,
            Err(e) => crate::migrate::AdoptReport { source: mb.source.clone(), target: mb.target.clone(), errors: vec![format!("{e:#}")], ..Default::default() },
        };
        progress.clear();
        rep.print();
        if !rep.ok() {
            bad += 1;
        }
    }
    drop(ticker);
    Ok(i32::from(bad > 0))
}

/// First SIGINT/SIGTERM: stop at the next item boundary. Second: leave at once (what is committed stays consistent).
fn install_signal_handlers(cancel: Arc<AtomicBool>) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut int), Ok(mut term)) = (signal(SignalKind::interrupt()), signal(SignalKind::terminate())) else { return };
        tokio::spawn(async move {
            tokio::select! { _ = int.recv() => {}, _ = term.recv() => {} }
            cancel.store(true, Ordering::Relaxed);
            eprintln!("\ninterrupt received: finishing the current item, then stopping (press Ctrl-C again to stop at once)");
            tokio::select! { _ = int.recv() => {}, _ = term.recv() => {} }
            eprintln!("stopped at once; re-run to continue");
            std::process::exit(130);
        });
    }
    #[cfg(not(unix))]
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        cancel.store(true, Ordering::Relaxed);
        eprintln!("\ninterrupt received: finishing the current item, then stopping");
        let _ = tokio::signal::ctrl_c().await;
        std::process::exit(130);
    });
}

async fn public_folders(common: &Common, a: PublicFolderArgs) -> Result<i32> {
    let mut maps: Vec<PublicFolderMap> = a.maps.iter().map(|m| PublicFolderMap::parse(m).map_err(|e| anyhow!(e))).collect::<Result<_>>()?;
    for m in &a.pf_maps {
        maps.push(PublicFolderMap::to_public(m).map_err(|e| anyhow!(e))?);
    }
    let factory = SourceFactory::new(common)?;
    let src = factory.public_folder_source(a.pf_mailbox.as_deref(), a.pf_mailbox_guid.as_deref(), a.pf_as.as_deref())?;
    let (data_dir, mut store_opts) = target_config(common)?;
    if a.verify {
        let store = Store::open_with(&data_dir, store_opts).await.with_context(|| format!("opening the exmail data directory {}", data_dir.display()))?;
        let mut bad = 0;
        for m in &maps {
            let rep = verify::verify_public_folder(&src, &store, m, &common.state_dir, a.sample).await;
            rep.print();
            if !rep.ok() {
                bad += 1;
            }
        }
        return Ok(i32::from(bad > 0));
    }
    match a.synchronous {
        Some(SyncChoice::Full) => store_opts.durability = ex_store::Durability::Full,
        Some(SyncChoice::Normal) => store_opts.durability = ex_store::Durability::Normal,
        None => {}
    }
    let durability = store_opts.durability;
    let store = if a.dry_run && !data_dir.join("store.db").exists() { None } else { Some(Store::open_with(&data_dir, store_opts).await.with_context(|| format!("opening the exmail data directory {}", data_dir.display()))?) };
    let cancel = Arc::new(AtomicBool::new(false));
    install_signal_handlers(cancel.clone());
    let progress = Progress::new(common.progress, common.quiet, common.progress_interval_ms.map(Duration::from_millis));
    let opts = Options {
        dry_run: a.dry_run,
        exclude_folders: a.exclude_folders,
        max_item_bytes: a.max_item_mb << 20,
        sync_batch: a.sync_batch.clamp(10, 512),
        state_dir: common.state_dir.clone(),
        quiet: common.quiet,
        cancel: cancel.clone(),
        progress: progress.clone(),
        durability,
        report_dir: a.report_dir,
        skip_permission_report: a.no_permission_report,
        ..Default::default()
    };
    let migrator = Migrator::new(store, opts);
    let ticker = progress.start();
    let mut reports: Vec<Report> = Vec::new();
    for m in &maps {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress.line(&format!("copying public folder {} -> {}{}", m.display(), if m.is_public() { "exmail public folders" } else { m.target.as_str() }, if a.dry_run { " (dry run)" } else { "" }));
        let rep = migrator.migrate_public_folder(&src, m).await;
        progress.clear();
        rep.print();
        reports.push(rep);
    }
    drop(ticker);
    let bad = reports.iter().filter(|r| !r.ok()).count();
    println!("\n{} public folder mapping(s): {} ok, {} with errors", reports.len(), reports.len() - bad, bad);
    if reports.iter().any(|r| r.interrupted) || cancel.load(Ordering::Relaxed) {
        println!("interrupted: the copy so far is kept. Run the same command again to continue.");
        return Ok(130);
    }
    Ok(i32::from(bad > 0))
}

async fn verify_cmd(common: &Common, a: VerifyArgs) -> Result<i32> {
    let mailboxes = load_mailboxes(common)?;
    if mailboxes.is_empty() {
        bail!("no mailboxes: give --users file.csv and/or --mailbox source[=target]");
    }
    let (data_dir, store_opts) = target_config(common)?;
    let store = Store::open_with(&data_dir, store_opts).await.with_context(|| format!("opening the exmail data directory {}", data_dir.display()))?;
    let factory = SourceFactory::new(common)?;
    let mut bad = 0;
    for mb in &mailboxes {
        let rep = match factory.source_for(mb) {
            Ok(src) => verify::verify_mailbox(&src, &store, mb, &common.state_dir, a.sample).await,
            Err(e) => verify::VerifyReport { source: mb.source.clone(), target: mb.target.clone(), problems: vec![format!("{e:#}")], ..Default::default() },
        };
        rep.print();
        if !rep.ok() {
            bad += 1;
        }
    }
    Ok(i32::from(bad > 0))
}

async fn list_mailboxes(common: &Common, a: ListArgs) -> Result<i32> {
    let factory = SourceFactory::new(common)?;
    let src = Source::new(factory.admin_client()?);
    let queries: Vec<String> = if a.queries.is_empty() { ('a'..='z').chain('0'..='9').map(String::from).collect() } else { a.queries };
    let mut seen = std::collections::BTreeMap::new();
    for q in queries {
        match src.resolve(&q).await {
            Ok(list) => {
                for r in list {
                    if r.mailbox_type == "Mailbox" && r.routing_type.eq_ignore_ascii_case("SMTP") && !r.address.is_empty() {
                        seen.entry(r.address.to_ascii_lowercase()).or_insert(r);
                    }
                }
            }
            Err(e) => eprintln!("query {q}: {e}"),
        }
    }
    println!("source,target,display_name,aliases");
    for r in seen.values() {
        let aliases: Vec<&String> = r.proxies.iter().filter(|p| !p.eq_ignore_ascii_case(&r.address)).collect();
        let name = r.display_name.replace('"', "\"\"");
        println!("{},{},\"{}\",{}", r.address, r.address, name, aliases.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(";"));
    }
    eprintln!("{} mailbox(es) found. The address book returns at most 100 matches per query: refine with --query if some are missing.", seen.len());
    Ok(0)
}

pub fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("EXMAIL_MIGRATE_LOG").unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).try_init();
}
