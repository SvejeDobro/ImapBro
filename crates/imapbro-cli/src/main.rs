use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use imapbro_core::archive::{Account, AuthKind, NewAccount, Security, now};
use imapbro_core::imap::{self, CertificateCheck, Connection, Server};
use imapbro_core::pack::{PackStore, TailAction};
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
