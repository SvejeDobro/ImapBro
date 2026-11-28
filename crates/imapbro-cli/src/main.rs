use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use chrono::{Local, NaiveDate, NaiveDateTime, NaiveTime};
use clap::{Args, Parser, Subcommand};
use imapbro_core::archive::{Account, AuthKind, NewAccount, Scope, Security, now};
use imapbro_core::imap::{self, CertificateCheck, Connection, Server};
use imapbro_core::pack::{PackStore, TailAction};
use imapbro_core::restore;
use imapbro_core::sync::{self, SyncOptions};
use imapbro_core::{Archive, PACKS_DIR, credentials};

/// Environment variable that supplies the account password, for scripts.
const PASSWORD_VARIABLE: &str = "IMAPBRO_PASSWORD";

#[derive(Parser)]
#[command(
    name = "imapbro",
    version,
    about = "Local e-mail archive for IMAP accounts"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a new, empty archive
    Init {
        /// Directory for the archive; must be empty or not exist yet
        archive: PathBuf,
    },
    /// Show what an archive contains
    Info {
        /// Archive directory
        archive: PathBuf,
    },
    /// Manage the IMAP accounts of an archive
    #[command(subcommand)]
    Account(AccountCommand),
    /// List an account's folders on the server and record them in the archive
    Folders {
        /// Archive directory
        archive: PathBuf,
        /// Account id, as shown by `info`
        account: i64,
        #[command(flatten)]
        connection: ConnectionOptions,
    },
    /// Choose which folders of an account are archived
    ///
    /// Works on the folders recorded by `folders`; run that first.
    Select {
        /// Archive directory
        archive: PathBuf,
        /// Account id, as shown by `info`
        account: i64,
        /// Folder names, as shown by `folders`
        folders: Vec<String>,
        /// Every folder of the account
        #[arg(long, conflicts_with = "folders")]
        all: bool,
        /// Stop archiving these folders; what is already archived stays
        #[arg(long)]
        remove: bool,
    },
    /// Fetch new mail and record changes in every selected folder
    Sync {
        /// Archive directory
        archive: PathBuf,
        /// Only this account
        #[arg(long)]
        account: Option<i64>,
        #[command(flatten)]
        connection: ConnectionOptions,
    },
    /// Put archived mail back on a server
    ///
    /// Restores the mail archived from one account into the same or another
    /// account of the archive. Mail the destination already holds is skipped,
    /// so a restore can be repeated or resumed.
    Restore {
        /// Archive directory
        archive: PathBuf,
        /// Account whose archived mail is restored
        #[arg(long)]
        from: i64,
        /// Account to restore into; the --from account if not given
        #[arg(long)]
        to: Option<i64>,
        /// Restore only this folder; may be given more than once
        #[arg(long = "folder", value_name = "NAME")]
        folders: Vec<String>,
        /// Restore the folders as they were at this local time, as far as the
        /// syncs recorded it: "2026-11-01" (end of that day) or "2026-11-01 14:30"
        #[arg(long, value_name = "TIME", conflicts_with = "include_deleted")]
        at: Option<String>,
        /// Also restore mail that has since been deleted on the server
        #[arg(long)]
        include_deleted: bool,
        /// Restore below this folder instead of into the original folders
        #[arg(long, value_name = "FOLDER")]
        into: Option<String>,
        /// Send a folder somewhere else, e.g. --map "Sent=Arhiva/Poslano"; may
        /// be given more than once
        #[arg(long = "map", value_name = "FROM=TO")]
        mappings: Vec<String>,
        /// Show what would be restored and change nothing
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        connection: ConnectionOptions,
    },
    /// Read every stored record and check it against its hash
    Verify {
        /// Archive directory
        archive: PathBuf,
    },
    /// Discard the database and rebuild it from the pack files
    Rebuild {
        /// Archive directory
        archive: PathBuf,
    },
}

#[derive(Subcommand)]
enum AccountCommand {
    /// Add an account after checking that the login works
    ///
    /// The password is asked for, or taken from IMAPBRO_PASSWORD, and kept in
    /// the system credential store.
    Add {
        /// Archive directory
        archive: PathBuf,
        /// Name to show for the account
        #[arg(long)]
        name: String,
        /// IMAP server host name
        #[arg(long)]
        host: String,
        /// Login name, usually the e-mail address
        #[arg(long)]
        username: String,
        /// Port; defaults to 993, or 143 with --starttls or --unencrypted
        #[arg(long)]
        port: Option<u16>,
        /// Connect unencrypted and upgrade with STARTTLS
        #[arg(long, conflicts_with = "unencrypted")]
        starttls: bool,
        /// Connect without any encryption; the password travels in the clear
        #[arg(long)]
        unencrypted: bool,
        #[command(flatten)]
        connection: ConnectionOptions,
    },
}

#[derive(Args)]
struct ConnectionOptions {
    /// Accept a TLS certificate that cannot be verified (self-signed, expired
    /// or issued for another name)
    #[arg(long)]
    accept_invalid_certs: bool,
}

impl ConnectionOptions {
    fn certificates(&self) -> CertificateCheck {
        if self.accept_invalid_certs {
            CertificateCheck::AcceptAny
        } else {
            CertificateCheck::Verify
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Command::Init { archive } => init(&archive),
        Command::Info { archive } => info(&archive),
        Command::Account(AccountCommand::Add {
            archive,
            name,
            host,
            username,
            port,
            starttls,
            unencrypted,
            connection,
        }) => {
            let security = if unencrypted {
                Security::Plain
            } else if starttls {
                Security::StartTls
            } else {
                Security::Tls
            };
            let account = NewAccount {
                name,
                port: port.unwrap_or(match security {
                    Security::Tls => 993,
                    Security::StartTls | Security::Plain => 143,
                }),
                host,
                username,
                security,
                auth: AuthKind::Password,
            };
            block_on(account_add(&archive, account, connection.certificates()))
        }
        Command::Folders {
            archive,
            account,
            connection,
        } => block_on(folders(&archive, account, connection.certificates())),
        Command::Select {
            archive,
            account,
            folders,
            all,
            remove,
        } => select(&archive, account, &folders, all, !remove),
        Command::Sync {
            archive,
            account,
            connection,
        } => block_on(sync_archive(&archive, account, connection.certificates())),
        Command::Restore {
            archive,
            from,
            to,
            folders,
            at,
            include_deleted,
            into,
            mappings,
            dry_run,
            connection,
        } => {
            let scope = match at {
                Some(text) => Scope::At(parse_local_time(&text)?),
                None if include_deleted => Scope::Everything,
                None => Scope::Current,
            };
            let mappings = mappings
                .iter()
                .map(|pair| {
                    pair.split_once('=')
                        .map(|(from, to)| (from.to_owned(), to.to_owned()))
                        .with_context(|| format!("--map expects FROM=TO, got {pair:?}"))
                })
                .collect::<Result<Vec<_>>>()?;
            let request = restore::Request {
                source_account: from,
                destination_account: to.unwrap_or(from),
                folders,
                scope,
                into,
                mappings,
            };
            block_on(restore_mail(
                &archive,
                request,
                dry_run,
                connection.certificates(),
            ))
        }
        Command::Verify { archive } => verify(&archive),
        Command::Rebuild { archive } => rebuild(&archive),
    }
}

fn block_on<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?
        .block_on(future)
}

fn open(dir: &Path) -> Result<Archive> {
    Archive::open(dir).with_context(|| format!("cannot open archive at {}", dir.display()))
}

fn init(dir: &Path) -> Result<ExitCode> {
    Archive::create(dir).context("cannot create the archive")?;
    println!("Created archive at {}", dir.display());
    Ok(ExitCode::SUCCESS)
}

fn info(dir: &Path) -> Result<ExitCode> {
    let archive = open(dir)?;
    let clean = report_recovery(&archive);

    let stats = archive.stats()?;
    println!(
        "{} messages ({} bytes), {} locations ({} still on the server)",
        stats.messages, stats.message_bytes, stats.locations, stats.live_locations
    );
    for account in archive.accounts()? {
        println!(
            "account {}: {} ({}@{}:{})",
            account.id, account.name, account.username, account.host, account.port
        );
        for folder in archive.folders(account.id)? {
            let mark = if folder.selected { "x" } else { " " };
            println!("  [{mark}] {}", imap::display_name(&folder.path));
        }
    }
    Ok(exit_code(clean))
}

async fn account_add(
    dir: &Path,
    account: NewAccount,
    certificates: CertificateCheck,
) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let duplicate = archive.accounts()?.into_iter().any(|known| {
        known.host.eq_ignore_ascii_case(&account.host)
            && known.port == account.port
            && known.username == account.username
    });
    if duplicate {
        bail!(
            "the archive already has an account for {} on {}:{}",
            account.username,
            account.host,
            account.port
        );
    }
    if account.security == Security::Plain {
        eprintln!(
            "warning: the connection is not encrypted; the password and all mail travel in the clear"
        );
    }

    let password = match std::env::var(PASSWORD_VARIABLE) {
        Ok(password) => password,
        Err(_) => rpassword::prompt_password(format!("Password for {}: ", account.username))
            .context("cannot read the password")?,
    };
    let server = Server {
        host: account.host.clone(),
        port: account.port,
        security: account.security,
        certificates,
    };
    let connection = Connection::connect(&server, &account.username, &password)
        .await
        .context("the login check failed; the account was not added")?;
    // The login worked, which is all this was for.
    let _ = connection.logout().await;

    credentials::store_password(&account.host, account.port, &account.username, &password)?;
    let name = account.name.clone();
    let id = archive.add_account(account, now())?;
    println!("Added account {id}: {name}");
    Ok(ExitCode::SUCCESS)
}

async fn folders(dir: &Path, account_id: i64, certificates: CertificateCheck) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let account = archive
        .accounts()?
        .into_iter()
        .find(|account| account.id == account_id)
        .with_context(|| format!("the archive has no account {account_id}"))?;
    let mut connection = connect(&account, certificates).await?;

    let listed = connection.list_folders().await?;
    for folder in listed.iter().filter(|folder| folder.selectable) {
        archive.see_folder(
            account.id,
            &folder.name,
            folder.delimiter.as_deref(),
            folder.special_use,
        )?;
    }
    let known = archive.folders(account.id)?;
    for folder in &listed {
        if !folder.selectable {
            println!("            {}", folder.display_name);
            continue;
        }
        let count = connection.message_count(&folder.name).await?;
        let selected = known
            .iter()
            .any(|known| known.path == folder.name && known.selected);
        let mark = if selected { "x" } else { " " };
        let role = folder
            .special_use
            .map(|role| format!("  ({role})"))
            .unwrap_or_default();
        println!("[{mark}] {count:>6}  {}{role}", folder.display_name);
    }
    let _ = connection.logout().await;
    Ok(ExitCode::SUCCESS)
}

fn select(
    dir: &Path,
    account_id: i64,
    names: &[String],
    all: bool,
    selected: bool,
) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let known = archive.folders(account_id)?;
    if known.is_empty() {
        bail!("no folders are recorded for account {account_id}; run `imapbro folders` first");
    }
    if !all && names.is_empty() {
        bail!("name the folders, or use --all");
    }
    let mut chosen = Vec::new();
    for folder in &known {
        let display = imap::display_name(&folder.path);
        if all
            || names
                .iter()
                .any(|name| *name == display || *name == folder.path)
        {
            chosen.push((folder, display));
        }
    }
    for name in names {
        let found = chosen
            .iter()
            .any(|(folder, display)| name == display || *name == folder.path);
        if !found {
            bail!("account {account_id} has no folder named {name:?}");
        }
    }
    for (folder, display) in chosen {
        if folder.selected != selected {
            archive.select_folder(folder.id, selected)?;
        }
        let mark = if selected { "x" } else { " " };
        println!("[{mark}] {display}");
    }
    Ok(ExitCode::SUCCESS)
}

async fn sync_archive(
    dir: &Path,
    only: Option<i64>,
    certificates: CertificateCheck,
) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let mut clean = report_recovery(&archive);
    let accounts: Vec<Account> = archive
        .accounts()?
        .into_iter()
        .filter(|account| only.is_none_or(|id| account.id == id))
        .collect();
    if accounts.is_empty() {
        bail!("there is no account to sync");
    }

    for account in accounts {
        println!("{}:", account.name);
        let mut connection = match connect(&account, certificates).await {
            Ok(connection) => connection,
            Err(error) => {
                eprintln!("  error: {error:#}");
                clean = false;
                continue;
            }
        };
        let outcomes = sync::sync_account(
            &mut archive,
            &mut connection,
            account.id,
            &SyncOptions::default(),
            &mut |folder, progress| {
                eprintln!(
                    "  {}: {}/{}",
                    imap::display_name(&folder.path),
                    progress.fetched,
                    progress.to_fetch
                );
            },
        )
        .await;
        match outcomes {
            Err(error) => {
                eprintln!("  error: {:#}", anyhow::Error::from(error));
                clean = false;
            }
            Ok(outcomes) => {
                if outcomes.is_empty() {
                    println!("  no folders are selected; choose some with `imapbro select`");
                }
                for outcome in outcomes {
                    let name = imap::display_name(&outcome.folder.path);
                    match outcome.result {
                        Ok(report) => {
                            let rescanned = if report.uidvalidity_changed {
                                ", folder was recreated on the server"
                            } else {
                                ""
                            };
                            println!(
                                "  {name}: {} new ({} bytes), {} flag changes, {} gone from the server{rescanned}",
                                report.fetched,
                                report.fetched_bytes,
                                report.flags_changed,
                                report.gone
                            );
                        }
                        Err(error) => {
                            eprintln!("  {name}: error: {:#}", anyhow::Error::from(error));
                            clean = false;
                        }
                    }
                }
            }
        }
        let _ = connection.logout().await;
    }
    Ok(exit_code(clean))
}

/// Reads "2026-11-01 14:30" or "2026-11-01" (taken as the end of that day)
/// as local time and returns Unix seconds.
fn parse_local_time(text: &str) -> Result<i64> {
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
        .or_else(|_| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .map(|date| date.and_time(NaiveTime::from_hms_opt(23, 59, 59).expect("valid time")))
        })
        .with_context(|| {
            format!("cannot read {text:?} as a time; use \"2026-11-01\" or \"2026-11-01 14:30\"")
        })?;
    let local = naive
        .and_local_timezone(Local)
        .earliest()
        .with_context(|| format!("{text} does not exist in the local time zone"))?;
    Ok(local.timestamp())
}

async fn restore_mail(
    dir: &Path,
    request: restore::Request,
    dry_run: bool,
    certificates: CertificateCheck,
) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let accounts = archive.accounts()?;
    let find = |id: i64| {
        accounts
            .iter()
            .find(|account| account.id == id)
            .with_context(|| format!("the archive has no account {id}"))
    };
    let source = find(request.source_account)?;
    let destination = find(request.destination_account)?;
    let mut connection = connect(destination, certificates).await?;

    let plan = restore::plan(&archive, &mut connection, &request).await?;
    println!("Restore from {} to {}:", source.name, destination.name);
    let mut to_restore = 0;
    for folder in &plan.folders {
        to_restore += folder.messages.len();
        let new = if folder.destination_exists {
            ""
        } else {
            " (new folder)"
        };
        println!(
            "  {} -> {}{new}: {} to restore ({} bytes), {} already there",
            imap::display_name(&folder.source.path),
            imap::display_name(&folder.destination),
            folder.messages.len(),
            folder.bytes(),
            folder.already_there
        );
    }
    if plan.folders.is_empty() {
        println!("  nothing is archived for this account in the chosen scope");
    }
    if dry_run {
        println!("Dry run: nothing was changed.");
        let _ = connection.logout().await;
        return Ok(ExitCode::SUCCESS);
    }
    if to_restore == 0 && plan.folders.iter().all(|folder| folder.destination_exists) {
        println!("Everything is already in place.");
        let _ = connection.logout().await;
        return Ok(ExitCode::SUCCESS);
    }

    let outcomes = restore::execute(
        &mut archive,
        &mut connection,
        &plan,
        &mut |folder, progress| {
            eprintln!(
                "  {}: {}/{}",
                imap::display_name(&folder.destination),
                progress.restored,
                progress.to_restore
            );
        },
    )
    .await;
    let _ = connection.logout().await;

    let (mut restored, mut failed, mut clean) = (0, 0, true);
    for outcome in outcomes {
        let name = imap::display_name(&plan.folders[outcome.folder].destination);
        match outcome.result {
            Ok(report) => {
                restored += report.restored;
                failed += report.failed.len();
                for failure in &report.failed {
                    eprintln!(
                        "  {name}: message {} not restored: {}",
                        failure.hash, failure.reason
                    );
                }
            }
            Err(error) => {
                eprintln!("  {name}: error: {:#}", anyhow::Error::from(error));
                clean = false;
            }
        }
    }
    println!("Restored {restored} messages, {failed} refused by the server.");
    if !clean {
        println!("Some folders failed; run the same command again to continue.");
    }
    Ok(exit_code(clean && failed == 0))
}

async fn connect(account: &Account, certificates: CertificateCheck) -> Result<Connection> {
    let password = match std::env::var(PASSWORD_VARIABLE) {
        Ok(password) => password,
        Err(_) => credentials::load_password(&account.host, account.port, &account.username)?
            .with_context(|| {
                format!(
                    "no stored password for {}; set {PASSWORD_VARIABLE}",
                    account.username
                )
            })?,
    };
    let server = Server {
        host: account.host.clone(),
        port: account.port,
        security: account.security,
        certificates,
    };
    Connection::connect(&server, &account.username, &password)
        .await
        .with_context(|| format!("cannot log in to {}", account.host))
}

fn verify(dir: &Path) -> Result<ExitCode> {
    // Read-only and without the archive lock, so it can run next to a sync.
    let store = PackStore::open_read_only(dir.join(PACKS_DIR))
        .with_context(|| format!("cannot open archive at {}", dir.display()))?;
    let report = store.verify()?;

    println!(
        "{} packs, {} records, {} bytes ({} on disk)",
        report.packs, report.records, report.raw_bytes, report.stored_bytes
    );
    if report.is_ok() {
        println!("OK");
        return Ok(ExitCode::SUCCESS);
    }
    let count = report.problems.len();
    for problem in report.problems {
        eprintln!("damaged: {:#}", anyhow::Error::from(problem));
    }
    eprintln!("{count} problems found");
    Ok(ExitCode::from(1))
}

fn rebuild(dir: &Path) -> Result<ExitCode> {
    let archive = Archive::rebuild(dir)
        .with_context(|| format!("cannot open archive at {}", dir.display()))?;
    println!(
        "Rebuilt the database from {} records",
        archive.replay_report().records
    );
    Ok(exit_code(report_recovery(&archive)))
}

/// Prints what opening the archive had to repair or could not apply.
/// Returns whether the database reflects everything in the packs.
fn report_recovery(archive: &Archive) -> bool {
    if let Some(recovery) = archive.packs().tail_recovery() {
        let what = match recovery.action {
            TailAction::Truncated => "removed an unfinished record",
            TailAction::Sealed => "left unreadable data in place",
        };
        eprintln!(
            "note: {what} at the end of pack {} ({} bytes at offset {})",
            recovery.pack_id, recovery.bytes, recovery.offset
        );
    }
    let report = archive.replay_report();
    for problem in &report.problems {
        eprintln!("not applied: {problem}");
    }
    report.problems.is_empty()
}

fn exit_code(clean: bool) -> ExitCode {
    if clean {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
