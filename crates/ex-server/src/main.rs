//! `exmail`: Exchange-compatible server for Linux.

mod acme;
mod certificates;
mod tls;
mod wirecase;
mod logline;
#[cfg(test)]
mod kerberos_tests;
#[cfg(test)]
mod ntlm_tests;
#[cfg(test)]
mod oauth_tests;
#[cfg(test)]
mod app_password_tests;
#[cfg(test)]
mod eas_clientcert_tests;

use anyhow::{Context, bail};
use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use clap::{Parser, Subcommand};
use ex_core::{Config, Protocol};
use ex_http::{
    AppState,
    proxy::{CLIENT, ClientInfo, ConnInfo, is_healthcheck_path, plain_http_allowed, plain_http_forbidden, resolve_client},
};
use ex_store::Store;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tracing::{debug, error, info, warn};

#[derive(Parser)]
#[command(version, about = "Exchange-compatible server")]
struct Args {
    /// Path to the TOML configuration file.
    #[arg(short, long, default_value = "/etc/exmail/exmail.toml", global = true)]
    config: PathBuf,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the server (default).
    Serve,
    /// Manage mailbox accounts.
    #[command(subcommand)]
    User(UserCommand),
    /// Active Directory synchronisation (`[ldap.sync]`, see docs/active-directory.md).
    #[command(subcommand)]
    Directory(DirectoryCommand),
    /// An Exchange Management Shell command: `exmail New-Mailbox -Shared -Name help`, `exmail Get-Recipient`, ...
    /// `exmail Get-Command` lists them; see docs/admin.md. They work on the store directly, also while the server runs.
    #[command(external_subcommand)]
    Shell(Vec<String>),
}

#[derive(Subcommand)]
enum DirectoryCommand {
    /// Read groups, members and user attributes from AD now and print what changed.
    Sync {
        /// Print what would change; write nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum UserCommand {
    /// Create a mailbox. The password is read from the terminal, or from stdin when piped.
    Add {
        address: String,
        #[arg(long)]
        name: Option<String>,
        /// Create without a password (cannot log in until `passwd` is run).
        #[arg(long)]
        no_password: bool,
    },
    /// Set a mailbox password.
    Passwd { address: String },
    /// Add a secondary SMTP address to a mailbox.
    Alias { address: String, alias: String },
    /// List mailboxes with their password source.
    List,
    /// Choose where a mailbox's password is checked: Active Directory (`ldap`), the local password (`local`), or
    /// `federated`: the mailbox signs in through the identity provider, its own password is refused and only
    /// app passwords work for Basic, IMAP, POP and SMTP.
    Auth {
        address: String,
        source: AuthArg,
        /// With `federated`: protocols (comma-separated) on which the mailbox's own password is still accepted.
        #[arg(long, value_delimiter = ',')]
        allow_main_password: Vec<String>,
        /// With `ldap`: the DN or UPN to bind as in AD (default: derived from the mailbox address, see [ldap]).
        #[arg(long)]
        login: Option<String>,
    },
    /// Check a password against the source that applies to a mailbox (prompts for it) and say why it failed.
    TestLogin { address: String },
    /// Per-device app passwords for clients that cannot sign in through the identity provider (not an Exchange feature).
    #[command(subcommand)]
    AppPassword(AppPasswordCommand),
}

#[derive(Subcommand)]
enum AppPasswordCommand {
    /// Create an app password. The secret is printed once and cannot be shown again.
    Add {
        mailbox: String,
        /// Device name, e.g. "Anna's iPhone".
        label: String,
        /// Comma-separated: activesync, ews, imap, pop, smtp, mapi, autodiscover, owa (default: all but owa).
        #[arg(long, value_delimiter = ',')]
        protocols: Vec<String>,
    },
    /// List the app passwords of a mailbox (never the secrets).
    List { mailbox: String },
    /// Revoke an app password by the id `list` shows.
    Revoke { mailbox: String, id: i64 },
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum AuthArg {
    Ldap,
    Local,
    Federated,
}

/// `2026-12-12 09:30:00 UTC` for Unix seconds.
fn utc(t: i64) -> String {
    let (days, secs) = (t.div_euclid(86400), t.rem_euclid(86400));
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC", secs / 3600, secs % 3600 / 60, secs % 60)
}

fn parse_protocols(list: &[String]) -> anyhow::Result<Vec<ex_store::AppProtocol>> {
    list.iter()
        .map(|p| ex_store::AppProtocol::parse(p).with_context(|| format!("unknown protocol {p:?} (activesync, ews, imap, pop, smtp, mapi, autodiscover, owa)")))
        .collect()
}

/// Stack of every runtime worker thread. The protocol handlers are deep async state machines (an OWA action calls the
/// EWS operation, which renders items), and a debug build overflowed tokio's default 2 MiB in the calendar view; a
/// stack overflow aborts the whole server, so the workers get room to spare.
const WORKER_STACK: usize = 16 * 1024 * 1024;

fn main() -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread().enable_all().thread_stack_size(WORKER_STACK).build()?.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    // html5ever (the HTML parser behind the text conversion of HTML bodies and OWA's body filter) logs the warning
    // "foster parenting not implemented" for every HTML mail with text between the rows of a table, although it does
    // insert the text (in front of the table, as the HTML standard and browsers do): nothing is lost, so that one
    // message of its tree builder is not logged, unless RUST_LOG names html5ever.
    let mut filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    if !std::env::var("RUST_LOG").is_ok_and(|v| v.contains("html5ever"))
        && let Ok(d) = "html5ever::tree_builder=error".parse()
    {
        filter = filter.add_directive(d);
    }
    // The access log is not diagnostic output: it stays on at INFO whatever level RUST_LOG sets for the rest
    // ([logging] http_access turns it off), unless RUST_LOG names it.
    if !std::env::var("RUST_LOG").is_ok_and(|v| v.contains("exmail::access"))
        && let Ok(d) = "exmail::access=info".parse()
    {
        filter = filter.add_directive(d);
    }
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        // Colour codes only on a terminal: under systemd the log goes to journald as plain text.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        // One journal entry per event: CR/LF inside client-supplied values are escaped (logline.rs).
        .with_writer(|| logline::OneLine(std::io::stdout()))
        .init();

    let args = Args::parse();
    let text = std::fs::read_to_string(&args.config)
        .with_context(|| format!("reading {}", args.config.display()))?;
    let config = Config::from_toml(&text).context("parsing configuration")?;
    let command = args.command.unwrap_or(Command::Serve);
    let compression = match config.storage.compression {
        ex_core::config::CompressionSetting::None => ex_store::Compression::None,
        ex_core::config::CompressionSetting::Zstd => ex_store::Compression::Zstd(config.storage.zstd_level.clamp(1, 19)),
    };
    let store = Store::open_with(&config.data_dir, ex_store::StoreOptions { compression, durability: durability(&config), no_recoverable_items_purge: config.storage.disable_recoverable_items_purge, ..Default::default() })
        .await
        .with_context(|| format!("opening store in {}", config.data_dir.display()))?;
    // The accepted domains are the single source of mail flow: a store without a list is seeded from `domains` of the
    // config file (`InstallDefaultAcceptedDomain`), domains added to the file later are merged.
    ex_directory::transport::accepteddomain::prime(&store, &config.domains).await.context("seeding the accepted domains")?;

    match command {
        Command::Serve => serve(config, store).await,
        Command::User(cmd) => user(&store, &config, cmd).await,
        Command::Directory(DirectoryCommand::Sync { dry_run }) => directory_sync(&store, &config, dry_run).await,
        Command::Shell(args) => shell(&store, &config, &args).await,
    }
}

/// `exmail directory sync [--dry-run]`: one synchronisation run in the foreground.
async fn directory_sync(store: &Store, config: &Config, dry_run: bool) -> anyhow::Result<()> {
    match config.ldap.as_ref().map(|l| l.sync.is_some()) {
        Some(true) => {}
        Some(false) => bail!("there is no [ldap.sync] section in the configuration"),
        None => bail!("there is no [ldap] section in the configuration"),
    }
    ex_auth::configure(config.ldap.as_ref()).map_err(anyhow::Error::msg)?;
    let ldap = ex_auth::ldap().context("[ldap] not configured")?;
    match ldap.sync_directory(store, &config.domains, dry_run).await {
        Ok(summary) => {
            println!("{summary}");
            Ok(())
        }
        Err(e) => bail!("directory sync failed, nothing was changed in the last synchronised state: {e}"),
    }
}

/// `[storage] synchronous` as the store's durability.
fn durability(config: &Config) -> ex_store::Durability {
    match config.storage.synchronous {
        ex_core::config::SynchronousSetting::Full => ex_store::Durability::Full,
        ex_core::config::SynchronousSetting::Normal => ex_store::Durability::Normal,
    }
}

/// Runs an Exchange Management Shell command (`exmail <Cmdlet> -Param value ...`).
async fn shell(store: &Store, config: &Config, args: &[String]) -> anyhow::Result<()> {
    ex_auth::install_password_changer();
    let env = ex_directory::shell::Env {
        hostname: config.hostname.clone(),
        domains: config.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: config.data_dir.clone(),
        devices: Some(std::sync::Arc::new(ex_eas::EasDevices::new(config.data_dir.clone()).with_state(AppState { config: std::sync::Arc::new(config.clone()), store: store.clone(), tls: None }))),
        // The Inbox rules are converted by the EWS and OWA code, which works on the shared application state (no listeners are started here).
        inbox_rules: Some(std::sync::Arc::new(ex_owa::ShellInboxRules::new(AppState { config: std::sync::Arc::new(config.clone()), store: store.clone(), tls: None }))),
        dkim: Some(std::sync::Arc::new(ex_smtp::dkim::ShellDkim::new(config.dns.clone()))),
        certificates: Some(std::sync::Arc::new(certificates::ServerCertificates::new(config.clone()))),
    };
    // The handles stay unlocked (each write locks by itself). The log goes to stdout from whatever thread has something to
    // say, SQLite's connection threads among them (a statement slower than a second), so a lock held over this await
    // left that thread and the cmdlet waiting for each other for ever.
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    if let Err(e) = ex_directory::shell::run(store, &env, args, &mut out, &mut err).await {
        use std::io::Write;
        let _ = out.flush();
        eprintln!("{e}");
        std::process::exit(1);
    }
    Ok(())
}

async fn user(store: &Store, config: &Config, cmd: UserCommand) -> anyhow::Result<()> {
    let find = |addr: String| async move {
        store.account_by_address(&addr).await?.with_context(|| format!("no mailbox {addr}"))
    };
    match cmd {
        UserCommand::Add { address, name, no_password } => {
            let password = if no_password { None } else { Some(read_password()?) };
            let hash = password.as_deref().map(ex_auth::hash_password);
            let name = name.unwrap_or_else(|| address.split('@').next().unwrap_or(&address).to_owned());
            let a = store.create_account(&address, &name, hash.as_deref()).await?;
            if let Some(p) = &password {
                store.set_nt_hash(a.id, &ex_auth::nt_hash(p)).await?;
            }
            println!("created {} ({})", a.primary_address, a.display_name);
        }
        UserCommand::Passwd { address } => {
            let a = find(address).await?;
            ex_auth::set_password(store, a.id, &read_password()?).await?;
            println!("password set for {}", a.primary_address);
        }
        UserCommand::Alias { address, alias } => {
            let a = find(address).await?;
            store.add_address(a.id, &alias).await?;
            println!("{alias} -> {}", a.primary_address);
        }
        UserCommand::List => {
            let default = config.ldap.as_ref().map(|l| l.default_auth).unwrap_or_default();
            for a in store.accounts().await? {
                let aliases = store.addresses(a.id).await?;
                let setting = ex_auth::auth_setting(store, a.id).await?;
                let source = ex_auth::effective_source(setting.as_ref(), default);
                let mut auth = source.as_str().to_owned();
                if setting.is_none() {
                    auth += " (default)";
                }
                if let Some(l) = setting.as_ref().and_then(|s| s.ldap_login.as_deref()) {
                    auth += &format!(" login={l}");
                }
                if source == ex_core::config::AuthSource::Local && a.password_hash.is_none() {
                    auth += " (no password)";
                }
                if ex_auth::app_password::federated(store, a.id).await?.is_some() {
                    auth = format!("federated (app passwords only; underlying {auth})");
                }
                println!("{}\t{}\t{}\t{auth}", a.primary_address, a.display_name, aliases.join(","));
            }
        }
        UserCommand::Auth { address, source, login, allow_main_password } => {
            let a = find(address).await?;
            if source != AuthArg::Federated && !allow_main_password.is_empty() {
                bail!("--allow-main-password only applies to federated");
            }
            if source == AuthArg::Federated {
                if login.is_some() {
                    bail!("--login only applies to ldap");
                }
                let allowed = parse_protocols(&allow_main_password)?;
                let f = ex_auth::Federated { main_password: allowed.iter().map(|p| p.as_str().to_owned()).collect() };
                ex_auth::app_password::set_federated(store, a.id, Some(&f)).await?;
                println!("{}: federated; its own password is refused{}, only app passwords work", a.primary_address,
                    if allowed.is_empty() { String::new() } else { format!(" except on {}", f.main_password.join(", ")) });
                return Ok(());
            }
            // Going back to a password source ends federation.
            ex_auth::app_password::set_federated(store, a.id, None).await?;
            let setting = match source {
                AuthArg::Federated => unreachable!("handled above"),
                AuthArg::Local => {
                    if login.is_some() {
                        bail!("--login only applies to ldap");
                    }
                    if a.password_hash.is_none() {
                        bail!(
                            "{} has no local password, so switching to local would lock the mailbox out; run `exmail user passwd {}` first",
                            a.primary_address, a.primary_address
                        );
                    }
                    ex_auth::AuthSetting { source: ex_core::config::AuthSource::Local, ldap_login: None }
                }
                AuthArg::Ldap => {
                    if config.ldap.is_none() {
                        bail!("there is no [ldap] section in the configuration; add one before switching mailboxes to ldap");
                    }
                    if let Some(l) = &login
                        && (l.trim().is_empty() || l.chars().any(char::is_control))
                    {
                        bail!("--login must be a DN or user principal name without control characters");
                    }
                    ex_auth::AuthSetting { source: ex_core::config::AuthSource::Ldap, ldap_login: login }
                }
            };
            ex_auth::set_auth_setting(store, a.id, &setting).await?;
            match setting.source {
                ex_core::config::AuthSource::Ldap => println!(
                    "{}: passwords are now checked against Active Directory{}",
                    a.primary_address,
                    setting.ldap_login.as_deref().map(|l| format!(" (as {l})")).unwrap_or_default()
                ),
                ex_core::config::AuthSource::Local => println!("{}: passwords are now checked locally", a.primary_address),
            }
            println!("a running server may keep accepting the previous AD password for up to [ldap] cache_ttl_secs");
        }
        UserCommand::AppPassword(cmd) => match cmd {
            AppPasswordCommand::Add { mailbox, label, protocols } => {
                let a = find(mailbox).await?;
                let label = label.trim();
                if label.is_empty() || label.chars().any(char::is_control) {
                    bail!("the label must be a device name without control characters");
                }
                let protocols = if protocols.is_empty() { ex_store::AppProtocol::DEFAULT.to_vec() } else { parse_protocols(&protocols)? };
                let c = ex_auth::app_password::create(store, a.id, label, &protocols).await?;
                println!("app password {} for {} ({label}), valid for: {}", c.id, a.primary_address,
                    protocols.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(", "));
                println!("secret (shown once): {}", c.secret);
            }
            AppPasswordCommand::List { mailbox } => {
                let a = find(mailbox).await?;
                for r in store.app_passwords(a.id).await? {
                    let state = match r.revoked {
                        Some(t) => format!("revoked {}", utc(t)),
                        None => "active".to_owned(),
                    };
                    let used = match r.last_used {
                        Some(t) => format!("last used {} from {}", utc(t), r.last_ip.as_deref().unwrap_or("-")),
                        None => "never used".to_owned(),
                    };
                    println!("{}\t{}\t{state}\tcreated {}\t{used}\t{}", r.id, r.label, utc(r.created),
                        r.protocols.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(","));
                }
            }
            AppPasswordCommand::Revoke { mailbox, id } => {
                let a = find(mailbox).await?;
                match store.revoke_app_password(a.id, id).await {
                    Ok(()) => println!("app password {id} of {} revoked", a.primary_address),
                    Err(ex_store::Error::NotFound) => bail!("{} has no active app password {id}", a.primary_address),
                    Err(e) => return Err(e.into()),
                }
            }
        },
        UserCommand::TestLogin { address } => {
            use ex_auth::LoginCheck;
            let a = find(address).await?;
            ex_auth::configure(config.ldap.as_ref()).map_err(anyhow::Error::msg)?;
            let password = read_password_once()?;
            let (source, check) = ex_auth::test_login(store, &a, &password, ex_auth::ldap().map(|l| &**l)).await?;
            match check {
                LoginCheck::Accepted => println!("OK: {} accepted by {}", a.primary_address, source.as_str()),
                LoginCheck::Rejected(why) => bail!("FAILED: {} refused by {}: {why}", a.primary_address, source.as_str()),
                LoginCheck::Unavailable(why) => bail!("UNAVAILABLE: {} could not be checked against {}: {why}", a.primary_address, source.as_str()),
            }
        }
    }
    Ok(())
}

/// Reads a password once (terminal prompt, or the first line of stdin when piped).
fn read_password_once() -> anyhow::Result<String> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        Ok(rpassword::prompt_password("Password: ")?)
    } else {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }
}

fn read_password() -> anyhow::Result<String> {
    use std::io::IsTerminal;
    let pw = if std::io::stdin().is_terminal() {
        let a = rpassword::prompt_password("Password: ")?;
        if a != rpassword::prompt_password("Again: ")? {
            bail!("passwords do not match");
        }
        a
    } else {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        line.trim_end_matches(['\r', '\n']).to_owned()
    };
    if pw.is_empty() {
        bail!("empty password");
    }
    Ok(pw)
}

async fn serve(config: Config, store: Store) -> anyhow::Result<()> {
    info!(hostname = %config.hostname, data_dir = %config.data_dir.display(), "starting");
    if let Some(dir) = config.ecp.client_dir.as_deref() {
        let missing = ex_core::managed_resources::missing_libraries(dir);
        if !missing.is_empty() {
            let files: Vec<String> = missing.iter().map(|(lib, dir)| dir.join(format!("{}.dll", lib.assembly())).display().to_string()).collect();
            warn!(missing = %files.join(", "), "[ecp] client_dir: libraries are missing; pages that need them will be refused until they are copied and exmail is restarted");
        }
    }
    ex_auth::configure(config.ldap.as_ref()).map_err(anyhow::Error::msg).context("[ldap] configuration")?;
    if let Some(l) = ex_auth::ldap() {
        let l = l.clone();
        tokio::spawn(async move { l.probe().await });
    }
    let ad_sync = ex_auth::ldap().filter(|_| config.ldap.as_ref().and_then(|l| l.sync.as_ref()).is_some_and(|s| s.enabled)).cloned();
    // Full-text candidate index for FindItem QueryString searches (the existing indexing of old mail runs in the background).
    ex_eas::enable_search_index(&store).await.context("full-text index")?;
    ex_eas::forget_removed_mailboxes(&config.data_dir, &store).await.context("ActiveSync state of removed mailboxes")?;
    // The web mail list's sort and filter values (mail from before they were kept is read in the background).
    if config.webmail.enabled {
        ex_webmail::spawn_list_index(&store);
    }
    let (acceptor, certs) = tls::acceptor(&config).await?;
    let cert_auth = tls::cert_auth(&config, &certs)?;
    let acme = acme::Service::new(&config, &store);
    let state = AppState { config: Arc::new(config), store, tls: Some(acceptor.clone()) };
    // One-time move of exmail's older OWA option copies to OWA.UserOptions / the WorkHours message (logs its counts; a
    // mailbox that fails is retried at the next start and does not stop the server).
    ex_owa::migrate_legacy_options(&state).await;
    let app = Router::new().fallback(dispatch).with_state(state.clone());
    let mut tasks = tokio::task::JoinSet::new();
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let bind = |addr: std::net::SocketAddr, what: &'static str| async move {
        let l = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("binding {what} on {addr}"))?;
        info!(%addr, "{what} listening");
        anyhow::Ok(l)
    };

    if let Some(addr) = state.config.listen.https {
        tasks.spawn(tls::serve_http_with(bind(addr, "HTTPS").await?, Some(acceptor), cert_auth.clone(), app.clone(), Some(stop_rx.clone())));
    }
    let l = &state.config.listen;
    for (addr, mode) in [
        (l.smtp, ex_smtp::Mode::Relay),
        (l.submission, ex_smtp::Mode::Submission),
        (l.submissions, ex_smtp::Mode::Submissions),
    ] {
        if let Some(addr) = addr {
            tasks.spawn(ex_smtp::serve_until(bind(addr, "SMTP").await?, state.clone(), mode, ex_smtp::Limits::default(), stop_rx.clone()));
        }
    }
    for (addr, mode) in [(l.imap, ex_imap::Mode::Plain), (l.imaps, ex_imap::Mode::Implicit)] {
        if let Some(addr) = addr {
            tasks.spawn(ex_imap::serve_until(bind(addr, "IMAP").await?, state.clone(), mode, stop_rx.clone()));
        }
    }
    for (addr, mode) in [(l.pop3, ex_pop::Mode::Plain), (l.pop3s, ex_pop::Mode::Implicit)] {
        if let Some(addr) = addr {
            tasks.spawn(ex_pop::serve_until(bind(addr, "POP3").await?, state.clone(), mode, stop_rx.clone()));
        }
    }
    if let Some(addr) = state.config.listen.http {
        let listener = bind(addr, "HTTP").await?;
        let app = acme.on_plain_http(app.clone());
        tasks.spawn(tls::serve_http(listener, None, app, Some(stop_rx.clone())));
    }
    if tasks.is_empty() {
        bail!("no listeners enabled");
    }
    tasks.spawn(ex_smtp::run_queue(state.clone()));
    // The Birthday Assistant: keeps each mailbox's Birthdays calendar in step with its contacts
    {
        let store = state.store.clone();
        tasks.spawn(async move { ex_assist::birthday::run(store).await.map_err(anyhow::Error::from) });
    }
    // The Managed Folder Assistant: applies each mailbox's retention policy once a day.
    {
        let store = state.store.clone();
        tasks.spawn(async move { ex_assist::mrm::run(store).await.map_err(anyhow::Error::from) });
    }
    // The Reminders assistant's bookkeeping: `Reminder.Adjust` of recurring appointments.
    {
        let store = state.store.clone();
        tasks.spawn(async move { ex_assist::reminders::run(store).await.map_err(anyhow::Error::from) });
    }
    // The Scheduled Folder assistant: returns scheduled messages to the Inbox at their ReturnTime
    {
        let store = state.store.clone();
        tasks.spawn(async move { ex_owa::run_scheduled_folder(store).await.map_err(anyhow::Error::from) });
    }
    // The Recipient Cache population assistant: the People model's contacts, kept in each mailbox's hidden
    // Recipient Cache folder.
    {
        let store = state.store.clone();
        let directory = ex_http::directory(&state);
        tasks.spawn(async move { ex_assist::people::run(store, directory).await.map_err(anyhow::Error::from) });
    }
    // The Calendar Repair Assistant: a time-based assistant that runs every work cycle.
    {
        let policy = ex_assist::repair::RepairPolicy::default();
        if policy.enabled {
            tasks.spawn(calendar_repair(state.clone(), policy));
        }
    }
    // The automatic certificate (`Set-AcmeConfig`): the challenge responder and the renewals. It never returns, whatever happens to
    // a request, and does nothing while it is not enabled.
    {
        let (certs, stop) = (certs.clone(), stop_rx.clone());
        tasks.spawn(async move {
            acme.run(certs, stop).await;
            Ok(())
        });
    }
    // SIGHUP (systemctl reload exmail) and changed files reload the certificate for every TLS listener.
    tasks.spawn(async move {
        tls::watch(certs, cert_auth, tls::POLL_INTERVAL).await;
        Ok(())
    });
    tasks.spawn(collect_garbage(state.store.clone()));
    tasks.spawn(refresh_accepted_domains(state.store.clone()));
    {
        let state = state.clone();
        tasks.spawn(async move {
            ex_mapi::junk_rule::watch(state).await;
            Ok(())
        });
    }
    // The AD directory sync (`[ldap.sync] enabled`): groups, members and user attributes read from AD.
    if let Some(ldap) = ad_sync {
        let (store, domains) = (state.store.clone(), state.config.domains.clone());
        info!("AD directory sync enabled");
        tasks.spawn(async move {
            ex_auth::sync::run_sync_loop(ldap, store, domains).await;
            Ok(())
        });
    }
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
    let mut int = signal(SignalKind::interrupt()).context("installing the SIGINT handler")?;
    // Tasks alive when nothing but the listeners and background loops runs; what is above it at shutdown
    // are connections and deliveries still in flight.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let floor = alive_tasks().saturating_sub(tasks.len());
    // Receive connectors an administrator binds to other ports get listeners of their own, opened and closed as the
    // connectors change. Started after the
    // floor is taken: its accept loops end with it at shutdown and must not count as idle tasks.
    tasks.spawn(ex_smtp::serve_connectors(state.clone(), ex_smtp::CONNECTOR_POLL_INTERVAL, stop_rx.clone()));
    // Any listener stopping is fatal; SIGTERM (systemctl stop) and SIGINT stop the server gracefully.
    let result = tokio::select! {
        r = tasks.join_next() => match r {
            Some(Ok(r)) => r,
            Some(Err(e)) => Err(e.into()),
            None => Ok(()),
        },
        _ = term.recv() => { info!("SIGTERM: shutting down"); Ok(()) }
        _ = int.recv() => { info!("SIGINT: shutting down"); Ok(()) }
    };
    shutdown(tasks, stop_tx, floor, &state.store).await;
    result
}

/// How long shutdown lets in-flight requests, SMTP transactions and queue deliveries finish.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(20);

fn alive_tasks() -> usize {
    tokio::runtime::Handle::current().metrics().num_alive_tasks()
}

/// Graceful stop: close the listeners (no new connections), ask HTTP connections to finish their request,
/// wait (bounded) for the connection and delivery tasks, then flush and close the store. The outbound queue
/// is made of files written atomically, so entries not yet delivered simply stay for the next start.
async fn shutdown(mut tasks: tokio::task::JoinSet<anyhow::Result<()>>, stop: tokio::sync::watch::Sender<bool>, floor: usize, store: &Store) {
    let _ = stop.send(true);
    tasks.abort_all(); // accept loops, queue scheduler, certificate watcher, cleanup: listeners close now
    while tasks.join_next().await.is_some() {}
    let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
    while alive_tasks() > floor && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let left = alive_tasks().saturating_sub(floor);
    if left > 0 {
        warn!(left, "shutdown grace period over; closing connections still in progress");
    }
    if tokio::time::timeout(Duration::from_secs(5), store.close()).await.is_err() {
        warn!("store did not close in time");
    }
    info!("stopped");
}

/// HTTP.sys answers an HTTP/1.x POST/PUT with neither `Content-Length` nor `Transfer-Encoding` with this
/// page before IIS sees the request (live capture of ActiveSync and MAPI/HTTP POSTs). Byte-exact, 344 bytes.
const LENGTH_REQUIRED_BODY: &str = "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01//EN\"\"http://www.w3.org/TR/html4/strict.dtd\">\r\n\
<HTML><HEAD><TITLE>Length Required</TITLE>\r\n\
<META HTTP-EQUIV=\"Content-Type\" Content=\"text/html; charset=us-ascii\"></HEAD>\r\n\
<BODY><h2>Length Required</h2>\r\n\
<hr><p>HTTP Error 411. The request must be chunked or have a content length.</p>\r\n\
</BODY></HTML>\r\n";

fn length_required(req: &Request) -> Option<Response> {
    use axum::http::{Method, Version, header};
    let body_method = matches!(*req.method(), Method::POST | Method::PUT);
    let http1 = matches!(req.version(), Version::HTTP_10 | Version::HTTP_11);
    let h = req.headers();
    if !(body_method && http1) || h.contains_key(header::CONTENT_LENGTH) || h.contains_key(header::TRANSFER_ENCODING) {
        return None;
    }
    let mut r = (StatusCode::LENGTH_REQUIRED, LENGTH_REQUIRED_BODY).into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, "text/html; charset=us-ascii".parse().expect("static header"));
    h.insert(header::SERVER, "Microsoft-HTTPAPI/2.0".parse().expect("static header"));
    h.insert(header::CONNECTION, "close".parse().expect("static header"));
    Some(r)
}

/// Applies the reverse-proxy rules, then routes by Exchange virtual directory (case-insensitive, like IIS).
///
/// * The plain-HTTP listener (no TLS) answers 403 unless the TCP peer is loopback or a trusted proxy, so
///   Basic credentials never arrive in clear text from arbitrary clients.
/// * The client address and scheme come from `X-Forwarded-For` / `-Proto` only when the TCP peer is trusted.
///   They are set as a [`ClientInfo`] request extension and as the task-local `ex_http::proxy::CLIENT`.
async fn dispatch(State(state): State<AppState>, mut req: Request) -> Response {
    let proxy = &state.config.proxy;
    let Some(conn) = req.extensions().get::<ConnInfo>().copied() else {
        return route(state, req).await;
    };
    if !conn.tls && !plain_http_allowed(conn.peer.ip(), proxy) {
        warn!(peer = %conn.peer, "plain-HTTP request refused: peer is neither loopback nor in [proxy] trusted");
        return plain_http_forbidden();
    }
    let client = resolve_client(&conn, req.headers(), proxy);
    req.extensions_mut().insert(client);
    let proto = Protocol::from_path(req.uri().path());
    let conn_auth = req.extensions().get::<ex_http::ntlm::ConnAuth>().cloned().unwrap_or_default();
    // The URL base OAuth tokens are checked against, from the Host header when it is ours.
    let host = req.headers().get(axum::http::header::HOST).and_then(|v| v.to_str().ok()).map(str::to_owned).or_else(|| req.uri().authority().map(|a| a.to_string()));
    let base = ex_http::oauth::trusted_base(&state.config, &state.accepted_domains().names(), host.as_deref());
    let path = req.uri().path().to_owned();
    CLIENT.scope(client, ex_http::ntlm::scope_for(conn_auth, proto, base, path, route(state, req))).await
}

async fn route(state: AppState, req: Request) -> Response {
    // Time-to-headers for the `request` log line (streamed bodies, e.g. MAPI PROCESSING/PENDING, continue after it).
    let t0 = std::time::Instant::now();
    if let Some(r) = length_required(&req) {
        return r;
    }
    let path = req.uri().path().to_owned();
    if is_healthcheck_path(&path) && matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD) {
        return state.healthcheck().await;
    }
    let client = req.extensions().get::<ClientInfo>().map(|c| (c.ip, c.https));
    let method = req.method().clone();
    let request_type = req.headers().get("x-requesttype").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let hostname = state.config.hostname.clone();
    let access_log = state.config.logging.http_access;
    // Diagnostic labels only (no tokens, users or passwords): see ex_http::authlog.
    let log_host = ex_http::authlog::clip(req.headers().get(axum::http::header::HOST).and_then(|v| v.to_str().ok()).or(req.uri().authority().map(|a| a.as_str())), 100);
    let log_ua = ex_http::authlog::clip(req.headers().get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok()), 120);
    let log_query = ex_http::authlog::query(req.uri().query(), 200);
    let log_auth = ex_http::authlog::classify_authorization(req.headers().get(axum::http::header::AUTHORIZATION).and_then(|v| v.to_str().ok()));
    let cookies: Vec<String> = req.headers().get_all(axum::http::header::COOKIE).iter().filter_map(|v| v.to_str().ok()).map(str::to_owned).collect();
    let secure = client.is_some_and(|(_, https)| https);
    let resp = ex_http::ntlm::decorate(route_protocol(state, req, &path).await);
    // IIS and the Exchange front end add their headers around every virtual directory's answer.
    let resp = match Protocol::from_path(&path) {
        Some(p) => {
            let front = ex_http::iis::Front { hostname: &hostname, method: &method, path: &path, secure, cookies: cookies.iter().map(String::as_str).collect() };
            ex_http::iis::finish(&front, p, resp)
        }
        None => resp,
    };
    if let Some((ip, https)) = client.filter(|_| access_log) {
        // X-ResponseCode is MAPI over HTTP's own error code (0 = success), sent with HTTP 200.
        let mapi_code = resp.headers().get("x-responsecode").and_then(|v| v.to_str().ok()).unwrap_or("-");
        let resp_auth = if resp.status() == StatusCode::UNAUTHORIZED { ex_http::authlog::challenge_schemes(resp.headers()) } else { "-".to_owned() };
        // The access log (IIS W3C log): every request, at INFO whatever the diagnostic level ([logging] http_access).
        // client= comes first, before any client-supplied field, so fail2ban can anchor on it.
        info!(target: "exmail::access", client = %ip, https, %method, %path, query = %log_query, host = %log_host, ua = %log_ua, auth = %log_auth, resp_auth = %resp_auth, request_type = request_type.as_deref().unwrap_or("-"), status = resp.status().as_u16(), x_response_code = mapi_code, ms = t0.elapsed().as_millis() as u64, "request");
    }
    resp
}

/// Exchange answers an unhandled exception in a request with HTTP 500 and keeps serving; a panic in a protocol
/// handler does the same here instead of dropping the connection (the client would retry the same request forever).
async fn route_protocol(state: AppState, req: Request, path: &str) -> Response {
    use futures_util::FutureExt as _;
    let method = req.method().clone();
    let work = std::panic::AssertUnwindSafe(route_protocol_inner(state, req, path));
    match work.catch_unwind().await {
        Ok(resp) => resp,
        Err(payload) => {
            let msg = payload.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| payload.downcast_ref::<String>().cloned()).unwrap_or_default();
            error!(%method, %path, panic = %msg, "unhandled panic in request handler; answering 500");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn route_protocol_inner(state: AppState, req: Request, path: &str) -> Response {
    let path = path.to_owned();
    #[cfg(test)]
    if path == "/ews/__test_panic" {
        panic!("forced test panic");
    }
    // The additional web mail client (owner-approved, not an Exchange vdir): only with `[webmail] enabled`.
    // Otherwise `/mail/` is not routed and takes the IIS 404 below exactly as before.
    if ex_webmail::claims(&state.config, &path) {
        return ex_webmail::handle(state, req).await;
    }
    match Protocol::from_path(&path) {
        Some(Protocol::Autodiscover) => ex_autodiscover::handle(state, req).await,
        Some(Protocol::ActiveSync) => ex_eas::handle(state, req).await,
        Some(Protocol::Ews) => ex_ews::handle(state, req).await,
        Some(Protocol::Owa) => ex_owa::handle(state, req).await,
        Some(Protocol::Ecp) => ex_ecp::handle(state, req).await,
        Some(Protocol::MapiEmsmdb | Protocol::MapiNspi) => ex_mapi::handle(state, req).await,
        Some(Protocol::Oab) => ex_mapi::oab::handle(state, req).await,
        Some(p) => {
            warn!(?p, method = %req.method(), %path, "protocol not implemented yet");
            (StatusCode::NOT_IMPLEMENTED, format!("{p:?} not implemented yet\n")).into_response()
        }
        // IIS: no virtual directory and no file there. The lab answers an empty 404 with only `Server`.
        None => {
            let mut r = StatusCode::NOT_FOUND.into_response();
            r.headers_mut().insert(axum::http::header::SERVER, axum::http::HeaderValue::from_static("Microsoft-IIS/10.0"));
            r
        }
    }
}

/// Deletes unreferenced message files once an hour (files untouched for an hour, see `Store::collect_garbage`).
/// The first pass waits so that start-up is not slowed.
async fn calendar_repair(state: ex_http::AppState, policy: ex_assist::repair::RepairPolicy) -> anyhow::Result<()> {
    tokio::time::sleep(Duration::from_secs(600)).await;
    loop {
        match ex_smtp::assist::host(&state).await {
            Ok(host) => {
                let reports = ex_assist::repair::run_cycle(&host, &policy).await;
                let repaired: usize = reports.iter().map(|r| r.repaired).sum();
                debug!(mailboxes = reports.len(), repaired, "CalendarRepairAssistant work cycle done");
            }
            Err(e) => warn!(error = %e, "CalendarRepairAssistant could not read the directory"),
        }
        tokio::time::sleep(policy.work_cycle).await;
    }
}

/// Picks up changes to the accepted domains that another process made (`exmail New-AcceptedDomain` on the command line):
/// the in-process cmdlets update the cache themselves.
async fn refresh_accepted_domains(store: Store) -> anyhow::Result<()> {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(3));
    loop {
        tick.tick().await;
        if let Err(e) = ex_directory::transport::accepteddomain::refresh(&store).await {
            warn!(error = %e, "accepted domains refresh failed");
        }
    }
}

async fn collect_garbage(store: Store) -> anyhow::Result<()> {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
    let mut hours = 0u64;
    loop {
        tick.tick().await;
        if hours.is_multiple_of(24)
            && let Err(e) = store.clean_delivered_to(std::time::SystemTime::now().into()).await
        {
            warn!(error = %e, "forgetting old deliveries failed");
        }
        hours += 1;
        match store.collect_garbage(std::time::Duration::from_secs(3600)).await {
            Ok(st) if st.deleted > 0 => info!(examined = st.examined, deleted = st.deleted, "message file cleanup"),
            Ok(_) => {}
            Err(e) => warn!(error = %e, "message file cleanup failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn req(method: &str, headers: &[(&str, &str)]) -> Request {
        let mut b = axum::http::Request::builder().method(method).uri("/mapi/emsmdb/");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        b.body(Body::empty()).unwrap()
    }

    #[test]
    fn post_without_length_gets_httpsys_411() {
        assert_eq!(LENGTH_REQUIRED_BODY.len(), 344, "byte-exact copy of the live capture");
        let r = length_required(&req("POST", &[])).expect("411");
        assert_eq!(r.status(), StatusCode::LENGTH_REQUIRED);
        assert_eq!(r.headers()["server"], "Microsoft-HTTPAPI/2.0");
        assert_eq!(r.headers()["connection"], "close");
        assert_eq!(r.headers()["content-type"], "text/html; charset=us-ascii");
        assert!(length_required(&req("PUT", &[])).is_some());
        // A length (even 0), chunked encoding, or a method without a body is fine.
        assert!(length_required(&req("POST", &[("content-length", "0")])).is_none());
        assert!(length_required(&req("POST", &[("transfer-encoding", "chunked")])).is_none());
        assert!(length_required(&req("GET", &[])).is_none());
        assert!(length_required(&req("OPTIONS", &[])).is_none());
    }

    // ------------------------------------------------------------------ reverse-proxy rules

    use tower_service::Service as _;

    async fn app(extra: &str) -> (Router, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::from_toml(&format!(
            "hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n{extra}",
            dir.path()
        ))
        .unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let state = AppState { config: Arc::new(config), store, tls: None };
        (Router::new().fallback(dispatch).with_state(state), dir)
    }

    async fn send(app: &mut Router, peer: &str, tls: bool, path: &str, headers: &[(&str, &str)]) -> (StatusCode, String) {
        let mut r = req("GET", headers);
        *r.uri_mut() = path.parse().unwrap();
        r.extensions_mut().insert(ConnInfo { peer: peer.parse().unwrap(), tls });
        let resp = app.call(r).await.unwrap();
        let status = resp.status();
        (status, String::from_utf8_lossy(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).into_owned())
    }

    const TRUSTED: &str = "[proxy]\ntrusted = [\"10.0.0.5\", \"10.0.1.0/24\"]\n";

    #[tokio::test]
    async fn plain_http_refuses_strangers_but_serves_loopback_and_the_proxy() {
        let (mut app, _d) = app(TRUSTED).await;
        let basic = [("authorization", "Basic Ym9iOnNlY3JldA==")];
        for peer in ["203.0.113.7:5000", "10.0.2.9:5000", "[2001:db8::1]:5000"] {
            let (st, body) = send(&mut app, peer, false, "/Microsoft-Server-ActiveSync", &basic).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{peer}");
            assert!(body.starts_with("Forbidden") && body.len() < 200, "{body}");
            // Health checks are not special: strangers get nothing.
            assert_eq!(send(&mut app, peer, false, "/healthcheck", &[]).await.0, StatusCode::FORBIDDEN);
        }
        for peer in ["127.0.0.1:5000", "[::1]:5000", "10.0.0.5:5000", "10.0.1.200:5000"] {
            let (st, _) = send(&mut app, peer, false, "/nothing", &[]).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{peer}");
        }
        // The same stranger on the TLS listener is fine (it authenticates there).
        assert_eq!(send(&mut app, "203.0.113.7:5000", true, "/nothing", &[]).await.0, StatusCode::NOT_FOUND);
    }

    /// Captures the lines of the `exmail::access` target while a test runs (thread-local subscriber; the test
    /// runtime is single-threaded).
    #[derive(Clone, Default)]
    struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    fn capture_access() -> (Captured, tracing::subscriber::DefaultGuard) {
        let out = Captured::default();
        let w = out.clone();
        let sub = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_env_filter(tracing_subscriber::EnvFilter::new("warn,exmail::access=info"))
            .with_writer(move || w.clone())
            .finish();
        (out, tracing::subscriber::set_default(sub))
    }

    #[tokio::test]
    async fn access_log_at_info_by_default_and_off_by_config() {
        let (out, _g) = capture_access();
        let (mut on, _d) = app("").await;
        let ua = [("user-agent", "probe/1.0 x"), ("host", "192.0.2.10")];
        let mut r = req("GET", &ua);
        *r.uri_mut() = "/(X(A))/x.aspx?a=1&X-OWA-CANARY=secret".parse().unwrap();
        r.extensions_mut().insert(ConnInfo { peer: "203.0.113.7:4000".parse().unwrap(), tls: true });
        assert_eq!(on.call(r).await.unwrap().status(), StatusCode::NOT_FOUND);
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains(" INFO exmail::access: request client=203.0.113.7 https=true method=GET path=/(X(A))/x.aspx query=a=1&X-OWA-CANARY=*** host=192.0.2.10 ua=probe/1.0 x "), "{text}");
        assert!(text.contains(" status=404 "), "{text}");

        out.0.lock().unwrap().clear();
        let (mut off, _d2) = app("[logging]\nhttp_access = false\n").await;
        assert_eq!(send(&mut off, "203.0.113.7:4000", true, "/nothing", &[]).await.0, StatusCode::NOT_FOUND);
        assert!(out.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_panicking_handler_answers_500_and_the_app_keeps_serving() {
        let (mut app, _d) = app("").await;
        for _ in 0..2 {
            let (st, _) = send(&mut app, "127.0.0.1:1", true, "/ews/__test_panic", &[]).await;
            assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
        }
        let r = {
            let mut r = req("GET", &[]);
            *r.uri_mut() = "/ews/__test_panic".parse().unwrap();
            r.extensions_mut().insert(ConnInfo { peer: "127.0.0.1:1".parse().unwrap(), tls: true });
            app.call(r).await.unwrap()
        };
        assert!(r.headers().contains_key("server"), "IIS headers are added around the 500: {:?}", r.headers());
        assert_eq!(send(&mut app, "127.0.0.1:1", true, "/nothing", &[]).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn health_checks_need_no_credentials_and_leak_nothing() {
        let (mut app, _d) = app("").await;
        for path in [
            "/healthcheck", "/HealthCheck", "/owa/healthcheck.htm", "/EWS/healthcheck.htm", "/Microsoft-Server-ActiveSync/healthcheck.htm",
            "/mapi/healthcheck.htm", "/autodiscover/HEALTHCHECK.htm", "/oab/healthcheck.htm",
        ] {
            let (st, body) = send(&mut app, "127.0.0.1:1", false, path, &[]).await;
            assert_eq!((st, body.as_str()), (StatusCode::OK, "200 OK<br/>mail.example.test"), "{path}");
        }
        // Only the listed pages: other vdirs still demand credentials or do not exist.
        assert_eq!(send(&mut app, "127.0.0.1:1", false, "/ews/healthcheck", &[]).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(send(&mut app, "127.0.0.1:1", false, "/nothing/healthcheck.htm", &[]).await.0, StatusCode::NOT_FOUND);
    }

    /// `/mail/` (the additional web mail client) is routed only with `[webmail] enabled`. Without it, or with
    /// `enabled = false`, every `/mail` path answers byte for byte what an unrouted path answers.
    #[tokio::test]
    async fn webmail_paths_are_unchanged_unless_enabled() {
        async fn full(app: &mut Router, method: &str, path: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
            let mut r = req(method, &[("content-length", "0"), ("content-type", "application/json")]);
            *r.uri_mut() = path.parse().unwrap();
            r.extensions_mut().insert(ConnInfo { peer: "203.0.113.7:5000".parse().unwrap(), tls: true });
            let resp = app.call(r).await.unwrap();
            let (parts, body) = resp.into_parts();
            (parts.status, parts.headers, axum::body::to_bytes(body, 1 << 20).await.unwrap().to_vec())
        }
        for extra in ["", "[webmail]\nenabled = false\nproduct_name = \"X\"\n"] {
            let (mut app, _d) = app(extra).await;
            let reference = full(&mut app, "GET", "/nothing").await;
            assert_eq!(reference.0, StatusCode::NOT_FOUND);
            assert_eq!(reference.1.len(), 2, "{:?}", reference.1);
            assert_eq!(reference.1["content-length"], "0");
            assert_eq!(reference.1["server"], "Microsoft-IIS/10.0");
            assert!(reference.2.is_empty());
            for (method, path) in [
                ("GET", "/mail"), ("GET", "/mail/"), ("GET", "/mail/index.html"), ("GET", "/Mail/api/v1/me"),
                ("GET", "/mail/api/v1/me/mailFolders"), ("POST", "/mail/api/v1/session"), ("DELETE", "/mail/api/v1/session"),
                ("GET", "/mail/assets/../x"), ("GET", "/MAIL/inbox"),
            ] {
                assert_eq!(full(&mut app, method, path).await, reference, "{extra:?} {method} {path}");
            }
        }
        // Enabled: the client answers (and the IIS / front-end headers are not added to it).
        let (mut app, _d) = app("[webmail]\nenabled = true\n").await;
        let (st, h, _) = full(&mut app, "GET", "/mail/api/v1/me").await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert!(!h.contains_key("server") && !h.contains_key("x-powered-by"), "{h:?}");
        let (st, h, _) = full(&mut app, "GET", "/mail/inbox").await;
        assert_eq!((st, h["content-type"].to_str().unwrap()), (StatusCode::OK, "text/html; charset=utf-8"));
        // Other virtual directories are untouched.
        assert_eq!(full(&mut app, "GET", "/nothing").await.0, StatusCode::NOT_FOUND);
    }

    /// Every virtual directory's answer carries the IIS and front-end headers, as on the lab
    /// (analysis/live/http-headers/); a path outside them is IIS's bare 404.
    #[tokio::test]
    async fn answers_carry_the_iis_and_front_end_headers() {
        let (mut app, _d) = app("").await;
        let call = |method: &str, path: &str| {
            let mut r = req(method, &[("content-length", "0")]);
            *r.uri_mut() = path.parse().unwrap();
            r.extensions_mut().insert(ConnInfo { peer: "203.0.113.7:5000".parse().unwrap(), tls: true });
            r
        };
        let resp = app.call(call("POST", "/EWS/Exchange.asmx")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let h = resp.headers();
        // Date, then Content-Length, come last, as from HTTP.sys (lab-basic.txt).
        let names: Vec<_> = h.keys().map(|n| n.as_str()).collect();
        assert_eq!(names, ["server", "request-id", "x-owa-version", "www-authenticate", "x-powered-by", "x-feserver", "date", "content-length"]);
        assert_eq!(h["server"], "Microsoft-IIS/10.0");
        assert_eq!(h["x-feserver"], "MAIL");
        assert_eq!(h["x-owa-version"], "15.2.2562.57");
        assert_eq!(h["request-id"].len(), 36);

        let resp = app.call(call("GET", "/nothing/")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let names: Vec<_> = resp.headers().keys().map(|n| n.as_str()).filter(|n| *n != "content-length" && *n != "date").collect();
        assert_eq!(names, ["server"]);
        assert!(axum::body::to_bytes(resp.into_body(), 1024).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn owa_is_routed_and_sends_strangers_to_the_logon_form() {
        let (mut app, _d) = app("").await;
        let mut r = req("GET", &[]);
        *r.uri_mut() = "/OWA/".parse().unwrap();
        r.extensions_mut().insert(ConnInfo { peer: "203.0.113.7:5000".parse().unwrap(), tls: true });
        let resp = app.call(r).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FOUND);
        let loc = resp.headers()["location"].to_str().unwrap().to_owned();
        assert!(loc.starts_with("https://mail.example.test/owa/auth/logon.aspx?url="), "{loc}");
        // ASP.NET's redirect page (lab, byte for byte apart from the host).
        assert_eq!(resp.headers()["content-type"], "text/html; charset=utf-8");
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let href = loc.replace('&', "&amp;");
        assert_eq!(
            String::from_utf8_lossy(&body),
            format!("<html><head><title>Object moved</title></head><body>\r\n<h2>Object moved to <a href=\"{href}\">here</a>.</h2>\r\n</body></html>\r\n")
        );
        // The health check is still answered without credentials.
        assert_eq!(send(&mut app, "127.0.0.1:1", false, "/owa/healthcheck.htm", &[]).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn client_address_reaches_handlers_via_extension_and_task_local() {
        // The task-local is what authentication logging reads; check the dispatcher sets it from trusted proxies only.
        let proxy = Config::from_toml(&format!("hostname = \"h\"\n{TRUSTED}")).unwrap().proxy;
        let h = |v: &str| {
            let mut m = axum::http::HeaderMap::new();
            m.insert("x-forwarded-for", v.parse().unwrap());
            m
        };
        let conn = |p: &str| ConnInfo { peer: p.parse().unwrap(), tls: false };
        assert_eq!(ex_http::proxy::resolve_client(&conn("10.0.0.5:1"), &h("1.2.3.4, 10.0.1.9"), &proxy).ip.to_string(), "1.2.3.4");
        assert_eq!(ex_http::proxy::resolve_client(&conn("198.51.100.9:1"), &h("1.2.3.4"), &proxy).ip.to_string(), "198.51.100.9");
        let seen = CLIENT
            .scope(ex_http::proxy::resolve_client(&conn("10.0.0.5:1"), &h("1.2.3.4"), &proxy), async { ex_http::proxy::current_client() })
            .await;
        assert_eq!(seen, Some("1.2.3.4".parse().unwrap()));
        assert_eq!(ex_http::proxy::current_client(), None, "outside a request there is none");
    }

    #[tokio::test]
    async fn accept_loop_attaches_the_tcp_peer_to_every_request() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn echo(req: Request) -> String {
            format!("{:?}", req.extensions().get::<ConnInfo>().map(|c| (c.peer.ip().to_string(), c.tls)))
        }
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(tls::serve_http(l, None, Router::new().fallback(echo), None));
        let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
        c.write_all(b"GET /x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 200") && out.ends_with("Some((\"127.0.0.1\", false))"), "{out}");
    }

    #[tokio::test]
    async fn stop_signal_lets_the_request_in_progress_finish_and_closes_idle_connections() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn slow() -> &'static str {
            tokio::time::sleep(Duration::from_millis(600)).await;
            "done"
        }
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let server = tokio::spawn(tls::serve_http(l, None, Router::new().fallback(slow), Some(rx)));
        // One connection with a request in flight, one idle keep-alive connection that has finished a request.
        let mut idle = tokio::net::TcpStream::connect(addr).await.unwrap();
        idle.write_all(b"GET /x HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
        let mut buf = [0u8; 512];
        let n = idle.read(&mut buf).await; // waits for the answer of the first request
        assert!(n.unwrap() > 0);
        let mut busy = tokio::net::TcpStream::connect(addr).await.unwrap();
        busy.write_all(b"GET /x HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
        let mut busy2 = tokio::net::TcpStream::connect(addr).await.unwrap();
        busy2.write_all(b"GET /y HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        tx.send(true).unwrap();
        server.abort(); // the accept loop stops: the listener closes
        let (mut out, mut out2) = (String::new(), String::new());
        busy.read_to_string(&mut out).await.unwrap();
        busy2.read_to_string(&mut out2).await.unwrap();
        for o in [&out, &out2] {
            assert!(o.starts_with("HTTP/1.1 200") && o.ends_with("done"), "the request in progress finished: {o}");
        }
        assert_eq!(idle.read(&mut buf).await.unwrap(), 0, "the idle keep-alive connection was closed");
        assert!(tokio::net::TcpStream::connect(addr).await.is_err(), "no new connections after the stop");
    }
}
