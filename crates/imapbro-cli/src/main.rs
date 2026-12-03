mod prefs;

use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use clap::{Args, Parser, Subcommand};
use imapbro_core::archive::{Account, AuthKind, NewAccount, Scope, Security, now};
use imapbro_core::imap::{self, CertificateCheck, Connection, Login, Server};
use imapbro_core::license::{self, HOME_MAILBOXES, LicenseError};
use imapbro_core::pack::{PackStore, TailAction};
use imapbro_core::restore;
use imapbro_core::search::Query;
use imapbro_core::sync::{self, SyncOptions, Update};
use imapbro_core::transfer::{self, ExportScope, ImportProgress, ImportReport, ImportStage};
use imapbro_core::{Archive, PACKS_DIR, credentials, message, oauth};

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
    },
    /// Bring the search index up to date
    ///
    /// `sync` does this on its own; this is for after `rebuild`.
    Index {
        /// Archive directory
        archive: PathBuf,
        /// Throw the index away and build it again from every message
        #[arg(long)]
        rebuild: bool,
    },
    /// Find messages, newest first
    ///
    /// Words match anywhere, ignoring case and diacritics. Narrow with
    /// from:, to:, subject:, file:, has:attachment, since:31.1.2026 and
    /// before:2026-02-28; put a phrase in quotes. No query lists everything.
    Search {
        /// Archive directory
        archive: PathBuf,
        /// What to look for
        query: Vec<String>,
        /// Only messages of this account
        #[arg(long)]
        account: Option<i64>,
        /// Only messages of this folder of the account
        #[arg(long, value_name = "NAME", requires = "account")]
        folder: Option<String>,
        /// Most messages to show
        #[arg(long, default_value_t = 50)]
        limit: u32,
        /// Print only how many messages match
        #[arg(long)]
        count: bool,
    },
    /// Show one message, or save it as an .eml file
    Show {
        /// Archive directory
        archive: PathBuf,
        /// The message's id, or its beginning, as printed by `search`
        message: String,
        /// Write the original message to this file instead of showing it
        #[arg(long, value_name = "FILE")]
        eml: Option<PathBuf>,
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
    /// Bring mail files into the archive
    ///
    /// Takes a directory of .eml files, whose sub-directories become folders,
    /// or one mbox file. The mail goes into a local account, one without a
    /// server. Importing the same files again adds nothing.
    Import {
        /// Archive directory
        archive: PathBuf,
        /// Directory of .eml files, or an mbox file
        path: PathBuf,
        /// Name of the local account to import into; created if there is none
        #[arg(long, value_name = "NAME", default_value = "Imported")]
        account: String,
        /// Folder for the messages of an mbox file; the file's name if not given
        #[arg(long, value_name = "NAME")]
        folder: Option<String>,
    },
    /// Write archived mail out as .eml files, or as mbox files
    ///
    /// Each account gets a directory and each folder one below it (or, with
    /// --mbox, a file). Everything archived is written, including mail that
    /// has since been deleted on the server. Existing files are never
    /// overwritten.
    Export {
        /// Archive directory
        archive: PathBuf,
        /// Directory to write into; created if it does not exist
        dir: PathBuf,
        /// Only this account
        #[arg(long, value_name = "ID")]
        account: Option<i64>,
        /// Only this folder: its name together with --account, or its id as
        /// shown by `info`
        #[arg(long, value_name = "NAME|ID")]
        folder: Option<String>,
        /// Write one mbox file per folder instead of one .eml file per message
        #[arg(long)]
        mbox: bool,
    },
    /// Send archived mail to an IMAP mailbox that need not be in the archive
    ///
    /// Folders keep their names; mail of several accounts goes below a folder
    /// per account. Everything archived is sent, including mail that has
    /// since been deleted on the server it came from. What the mailbox
    /// already holds, by Message-ID, is not sent again, so the command can be
    /// repeated. The mailbox does not become an account and nothing is
    /// written to the archive.
    ///
    /// The password is taken from IMAPBRO_PASSWORD, or else the one stored
    /// for that mailbox, or else asked for.
    ExportImap {
        /// Archive directory
        archive: PathBuf,
        /// IMAP server host name
        #[arg(long)]
        host: String,
        /// Login name, usually the e-mail address
        #[arg(long)]
        username: String,
        /// Port; defaults to 993, or 143 with --starttls
        #[arg(long)]
        port: Option<u16>,
        /// Connect unencrypted and upgrade with STARTTLS
        #[arg(long)]
        starttls: bool,
        /// Only this account
        #[arg(long, value_name = "ID")]
        account: Option<i64>,
        /// Only this folder: its name together with --account, or its id as
        /// shown by `info`
        #[arg(long, value_name = "NAME|ID")]
        folder: Option<String>,
        /// Put everything below this folder of the mailbox
        #[arg(long, value_name = "FOLDER")]
        into: Option<String>,
        /// Show what would be sent and send nothing
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        connection: ConnectionOptions,
    },
    /// Show which edition this computer runs, or manage its license key
    ///
    /// ImapBro Home needs no key and archives up to four mailboxes on one
    /// computer. A key of ImapBro Pro lifts that limit. Without a
    /// subcommand this says which edition is in use and which mailboxes
    /// this computer archives.
    License {
        #[command(subcommand)]
        command: Option<LicenseCommand>,
    },
    /// Read every stored record and check it against its hash
    Verify {
        /// Archive directory
        archive: PathBuf,
    },
    /// Erase deleted messages from the disk and free their space
    ///
    /// The app does this by itself when a message is deleted; this is for
    /// archives where that was cut short.
    Compact {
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
enum LicenseCommand {
    /// Activate a license key of ImapBro Pro on this computer
    ///
    /// Asks the license server, so it needs the internet. The key is kept
    /// in the system credential store.
    Activate {
        /// The key, as it came with the purchase
        key: String,
    },
    /// Ask the license server now whether the key still stands
    Check,
    /// Take the license off this computer, so that its key can be used on
    /// another
    Remove,
}

#[derive(Subcommand)]
enum AccountCommand {
    /// Add an account after checking that the login works
    ///
    /// The password is asked for, or taken from IMAPBRO_PASSWORD, and kept in
    /// the system credential store.
    ///
    /// With --google there is no password: the account is signed in to on
    /// Google's page in a browser on this computer, and what is kept is the
    /// permission that gives. That needs this program's registration with
    /// Google, in IMAPBRO_GOOGLE_CLIENT_ID and IMAPBRO_GOOGLE_CLIENT_SECRET
    /// or in google-oauth.json beside the app's settings.
    Add {
        /// Archive directory
        archive: PathBuf,
        /// Name to show for the account
        #[arg(long)]
        name: String,
        /// IMAP server host name; imap.gmail.com with --google
        #[arg(long, required_unless_present = "google")]
        host: Option<String>,
        /// Sign in on Google's page instead of with a password
        #[arg(long, conflicts_with_all = ["starttls", "unencrypted"])]
        google: bool,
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
    /// Trust the certificate an account's server presents right now
    ///
    /// For servers whose certificate cannot be verified (self-signed, expired
    /// or issued for another name). Shows the certificate's fingerprint and
    /// remembers it for the account; compare it with what the server's
    /// administrator gives you.
    Trust {
        /// Archive directory
        archive: PathBuf,
        /// Account id, as shown by `info`
        account: i64,
        /// Stop trusting a remembered certificate instead
        #[arg(long)]
        forget: bool,
    },
    /// Remove an account, with the mail no other account has
    ///
    /// The account's folders and logs leave the archive, and so does every
    /// message that only this account had; those are erased from the disk.
    /// Nothing is touched on the server. Without --yes it only says what
    /// it would do.
    Remove {
        /// Archive directory
        archive: PathBuf,
        /// Account id, as shown by `info`
        account: i64,
        /// Do it
        #[arg(long)]
        yes: bool,
        /// Leave the account's password or sign-in in the system's
        /// credential store, for another archive that uses it
        #[arg(long)]
        keep_password: bool,
    },
}

#[derive(Args)]
struct ConnectionOptions {
    /// Accept a TLS certificate that cannot be verified (self-signed, expired
    /// or issued for another name). `account add` remembers the certificate
    /// for the account, after which this is no longer needed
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
            if error.chain().any(imapbro_core::disk_full) {
                eprintln!(
                    "The disk is full. What was archived before is safe; free some space and                      run the command again."
                );
            }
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
            google,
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
                host: host.unwrap_or_else(|| "imap.gmail.com".to_owned()),
                username,
                security,
                auth: if google {
                    AuthKind::OAuth2
                } else {
                    AuthKind::Password
                },
            };
            block_on(account_add(&archive, account, connection.certificates()))
        }
        Command::Account(AccountCommand::Trust {
            archive,
            account,
            forget,
        }) => block_on(account_trust(&archive, account, forget)),
        Command::Account(AccountCommand::Remove {
            archive,
            account,
            yes,
            keep_password,
        }) => account_remove(&archive, account, yes, keep_password),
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
        Command::Sync { archive, account } => block_on(sync_archive(&archive, account)),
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
        Command::Index { archive, rebuild } => index(&archive, rebuild),
        Command::Search {
            archive,
            query,
            account,
            folder,
            limit,
            count,
        } => search(
            &archive,
            &query.join(" "),
            account,
            folder.as_deref(),
            limit,
            count,
        ),
        Command::Show {
            archive,
            message,
            eml,
        } => show(&archive, &message, eml.as_deref()),
        Command::Import {
            archive,
            path,
            account,
            folder,
        } => import(&archive, &path, &account, folder.as_deref()),
        Command::Export {
            archive,
            dir,
            account,
            folder,
            mbox,
        } => export(&archive, &dir, account, folder.as_deref(), mbox),
        Command::ExportImap {
            archive,
            host,
            username,
            port,
            starttls,
            account,
            folder,
            into,
            dry_run,
            connection,
        } => {
            let security = if starttls {
                Security::StartTls
            } else {
                Security::Tls
            };
            let server = Server {
                port: port.unwrap_or(if starttls { 143 } else { 993 }),
                host,
                security,
                certificates: connection.certificates(),
            };
            export_imap(
                &archive,
                &server,
                &username,
                account,
                folder.as_deref(),
                into,
                dry_run,
            )
        }
        Command::License { command: None } => license_status(),
        Command::License {
            command: Some(LicenseCommand::Activate { key }),
        } => license_activate(&key),
        Command::License {
            command: Some(LicenseCommand::Check),
        } => license_check(),
        Command::License {
            command: Some(LicenseCommand::Remove),
        } => license_remove(),
        Command::Verify { archive } => verify(&archive),
        Command::Compact { archive } => compact(&archive),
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
            "account {}: {} ({})",
            account.id,
            account.name,
            mailbox(&account)
        );
        for folder in archive.folders(account.id)? {
            println!(
                "  [{}] {}  (folder {}{})",
                folder_mark(folder.selected, folder.decided),
                imap::display_name(&folder.path),
                folder.id,
                if folder.gone_at.is_some() {
                    ", no longer on the server"
                } else {
                    ""
                }
            );
        }
    }
    Ok(exit_code(clean))
}

/// Where an account's mail comes from, for listings.
fn mailbox(account: &Account) -> String {
    if account.is_local() {
        "imported mail, no server".to_owned()
    } else {
        format!("{}@{}:{}", account.username, account.host, account.port)
    }
}

/// Refuses, in the user's terms, what only an account with a server can do.
fn require_server(account: &Account) -> Result<()> {
    if account.is_local() {
        bail!(
            "account {} ({}) holds imported mail and has no server",
            account.id,
            account.name
        );
    }
    Ok(())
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
    if oauth::is_microsoft(&account.host) {
        bail!(
            "Microsoft 365 and Outlook.com mailboxes cannot be added yet: Microsoft accepts only \
             its own sign-in there, which is planned for a later version"
        );
    }
    let places = license::places(dir, &archive.accounts()?);
    if !places.room_for(&account.host, &account.username) {
        bail!(
            "ImapBro Home archives up to {HOME_MAILBOXES} mailboxes on one computer, and this \
             one has them ({}). Remove one of them, or activate ImapBro Pro with \
             `imapbro license activate KEY`; the account was not added",
            places
                .holders()
                .iter()
                .map(|held| held.mailbox.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if account.security == Security::Plain {
        eprintln!(
            "warning: the connection is not encrypted; the password and all mail travel in the clear"
        );
    }
    if account.auth == AuthKind::OAuth2 {
        let refresh = sign_in(&account).await?;
        credentials::store_token(&account.host, account.port, &account.username, &refresh)?;
        let name = account.name.clone();
        let id = archive.add_account(account, now())?;
        license::places(dir, &archive.accounts()?);
        println!("Added account {id}: {name}");
        return Ok(ExitCode::SUCCESS);
    }

    let password = match std::env::var(PASSWORD_VARIABLE) {
        Ok(password) => password,
        Err(_) => ask_password(&account.username)?,
    };
    let mut server = Server {
        host: account.host.clone(),
        port: account.port,
        security: account.security,
        certificates: CertificateCheck::Verify,
    };
    // Asked to accept a certificate that cannot be verified: accept the one
    // the server shows now, and only that one from here on.
    let mut pin = None;
    if certificates == CertificateCheck::AcceptAny && account.security != Security::Plain {
        let fingerprint = imap::probe_certificate(&server)
            .await
            .context("cannot read the server's certificate")?;
        server.certificates = CertificateCheck::Pinned(fingerprint);
        pin = Some(fingerprint);
    }
    let connection = Connection::connect(&server, &account.username, &password)
        .await
        .context("the login check failed; the account was not added")?;
    // The login worked, which is all this was for.
    let _ = connection.logout().await;

    credentials::store_password(&account.host, account.port, &account.username, &password)?;
    let name = account.name.clone();
    let id = archive.add_account(account, now())?;
    if let Some(fingerprint) = pin {
        archive.pin_certificate(id, Some(fingerprint))?;
        println!("Trusting the server's certificate, SHA-256 {fingerprint}");
    }
    license::places(dir, &archive.accounts()?);
    println!("Added account {id}: {name}");
    Ok(ExitCode::SUCCESS)
}

/// Asks the person at the terminal for a password. Run by a script or a
/// scheduled task there is nobody to answer, and the prompt, which reads the
/// console whatever the input is, would wait for ever: that is refused.
fn ask_password(username: &str) -> Result<String> {
    if !std::io::stdin().is_terminal() {
        bail!(
            "there is no password for {username}: set {PASSWORD_VARIABLE}, or run the command \
             in a terminal to be asked for it"
        );
    }
    rpassword::prompt_password(format!("Password for {username}: "))
        .context("cannot read the password")
}

/// Removes an account as the app does: from the archive, with the mail no
/// other account has, and that mail from the disk.
fn account_remove(dir: &Path, id: i64, yes: bool, keep_password: bool) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let account = archive
        .accounts()?
        .into_iter()
        .find(|known| known.id == id)
        .with_context(|| format!("the archive has no account {id}"))?;
    if !yes {
        println!(
            "This would remove account {id} ({}) and every message that only it has.",
            account.name
        );
        println!("Nothing was changed; run the command again with --yes to do it.");
        return Ok(ExitCode::from(1));
    }
    archive.remove_account(id)?;
    // Its place on this computer is free again.
    license::places(dir, &archive.accounts()?);
    if !account.is_local() && !keep_password {
        let _ = credentials::delete_password(&account.host, account.port, &account.username);
        let _ = credentials::delete_token(&account.host, account.port, &account.username);
    }
    println!("Removed account {id}: {}", account.name);
    // A removal cut short before its mail left the disk, which is what
    // `compact` is for: a test asks for one with this variable.
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("IMAPBRO_TEST_LEAVE_ON_DISK").is_some() {
        return Ok(ExitCode::SUCCESS);
    }
    let report = archive
        .compact()
        .context("the account is removed, but its mail is still on the disk")?;
    println!(
        "{} KB freed on the disk",
        report.bytes_reclaimed.div_ceil(1000)
    );
    Ok(ExitCode::SUCCESS)
}

/// Signs in to the mailbox of `account` on its provider's page, checks that
/// the server takes what that gives, and returns the token to keep.
async fn sign_in(account: &NewAccount) -> Result<String> {
    let provider = oauth::Provider::for_host(&account.host)
        .with_context(|| format!("signing in on a web page is not known for {}", account.host))?;
    let client = oauth::Client::for_host(&account.host).context(
        "this program has no registration with Google; set IMAPBRO_GOOGLE_CLIENT_ID and \
         IMAPBRO_GOOGLE_CLIENT_SECRET, or put google-oauth.json beside the app's settings",
    )?;
    let flow = oauth::Flow::start(provider, client, Some(&account.username))?;
    println!("Sign in as {} on this page:\n", account.username);
    println!("{}\n", flow.url());
    open_in_browser(flow.url());
    println!("Waiting for the sign-in in the browser; Ctrl+C gives up.");
    let tokens = flow.finish(&|| false)?;
    let refresh = tokens.refresh.context("the sign-in gave nothing to keep")?;

    let server = Server {
        host: account.host.clone(),
        port: account.port,
        security: account.security,
        certificates: CertificateCheck::Verify,
    };
    let connection = Connection::connect(&server, &account.username, Login::Token(tokens.access))
        .await
        .with_context(|| {
            format!(
                "the server did not take the sign-in; sign in on the page as {} and check \
                 that IMAP is allowed for the mailbox. The account was not added",
                account.username
            )
        })?;
    let _ = connection.logout().await;
    Ok(refresh)
}

/// Asks the system to show a page. If it cannot, the address was printed.
fn open_in_browser(url: &str) {
    // As in the app: a script that drives this program wants no browser.
    if std::env::var_os("IMAPBRO_NO_OPEN").is_some() {
        return;
    }
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("rundll32");
        command.args(["url.dll,FileProtocolHandler", url]);
        command
    } else if cfg!(target_os = "macos") {
        let mut command = std::process::Command::new("open");
        command.arg(url);
        command
    } else {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        command
    };
    let _ = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

async fn account_trust(dir: &Path, account_id: i64, forget: bool) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let account = archive
        .accounts()?
        .into_iter()
        .find(|account| account.id == account_id)
        .with_context(|| format!("the archive has no account {account_id}"))?;
    if forget {
        archive.pin_certificate(account.id, None)?;
        println!(
            "No certificate is trusted specially for {} any more.",
            account.name
        );
        return Ok(ExitCode::SUCCESS);
    }
    require_server(&account)?;
    let fingerprint = imap::probe_certificate(&Server::for_account(&account))
        .await
        .context("cannot read the server's certificate")?;
    archive.pin_certificate(account.id, Some(fingerprint))?;
    println!(
        "Trusting the certificate of {}:{}, SHA-256 {fingerprint}",
        account.host, account.port
    );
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
    let left = sync::record_folders(&mut archive, account.id, &listed)?;
    let known = archive.folders(account.id)?;
    for folder in &listed {
        if !folder.selectable {
            println!("            {}", folder.display_name);
            continue;
        }
        let count = connection.message_count(&folder.name).await?;
        let mark = known
            .iter()
            .find(|known| known.path == folder.name)
            .map_or("?", |known| folder_mark(known.selected, known.decided));
        let role = folder
            .special_use
            .map(|role| format!("  ({role})"))
            .unwrap_or_default();
        println!("[{mark}] {count:>6}  {}{role}", folder.display_name);
    }
    for (folder, messages) in left {
        println!(
            "{} is no longer on the server; what was archived from it stays ({messages} messages).",
            imap::display_name(&folder.path)
        );
    }
    let _ = connection.logout().await;
    Ok(ExitCode::SUCCESS)
}

/// `x` archived, blank not archived, `?` nobody has decided yet.
fn folder_mark(selected: bool, decided: bool) -> &'static str {
    match (selected, decided) {
        (true, _) => "x",
        (false, true) => " ",
        (false, false) => "?",
    }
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
        if folder.selected != selected || !folder.decided {
            archive.select_folder(folder.id, selected)?;
        }
        let mark = if selected { "x" } else { " " };
        println!("[{mark}] {display}");
    }
    Ok(ExitCode::SUCCESS)
}

async fn sync_archive(dir: &Path, only: Option<i64>) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let clean = report_recovery(&archive);
    let accounts = archive.accounts()?;
    if let Some(account) = accounts.iter().find(|account| Some(account.id) == only) {
        require_server(account)?;
    }
    // Local accounts are passed over; with nothing else there, say so.
    if !accounts
        .iter()
        .any(|account| !account.is_local() && only.is_none_or(|id| account.id == id))
    {
        bail!("there is no account to sync");
    }
    // The edition is the one the license server last agreed to; it is asked
    // again here once a week has passed.
    license::check_if_due(now());
    let places = license::places(dir, &accounts);
    let passed_over: Vec<i64> = accounts
        .iter()
        .filter(|account| !places.archives(account))
        .map(|account| account.id)
        .collect();
    if let Some(account) = accounts
        .iter()
        .find(|account| Some(account.id) == only && passed_over.contains(&account.id))
    {
        bail!(
            "account {} ({}) is not archived: {NO_PLACE}",
            account.id,
            account.name
        );
    }

    let password = |account: &Account| login_of(account).map_err(|error| format!("{error:#}"));
    let summary = sync::sync_archive(
        &mut archive,
        only,
        &password,
        &SyncOptions {
            passed_over,
            ..SyncOptions::default()
        },
        &mut |update| match update {
            Update::AccountStarted(account) => println!("{}:", account.name),
            Update::AccountPassedOver(account) => {
                println!("{}:", account.name);
                eprintln!("  not archived: {NO_PLACE}");
            }
            Update::AccountFailed { error, .. } => eprintln!("  error: {error}"),
            Update::AccountFinished(_) => {}
            Update::NothingSelected(_) => {
                println!("  no folders are selected; choose some with `imapbro select`");
            }
            Update::FolderProgress { folder, progress } => eprintln!(
                "  {}: {}/{}",
                imap::display_name(&folder.path),
                progress.fetched,
                progress.to_fetch
            ),
            Update::FolderFinished { folder, report } if report.left_server => println!(
                "  {}: no longer on the server; what was archived from it stays ({} messages)",
                imap::display_name(&folder.path),
                report.gone
            ),
            Update::FolderFinished { folder, report } => {
                let rescanned = if report.uidvalidity_changed {
                    ", folder was recreated on the server"
                } else {
                    ""
                };
                println!(
                    "  {}: {} new ({} bytes), {} flag changes, {} gone from the server{rescanned}",
                    imap::display_name(&folder.path),
                    report.fetched,
                    report.fetched_bytes,
                    report.flags_changed,
                    report.gone
                );
            }
            Update::FolderFailed { folder, error } => {
                eprintln!("  {}: error: {error}", imap::display_name(&folder.path));
            }
            Update::Indexing(progress) => {
                eprintln!("  indexing: {}/{}", progress.indexed, progress.to_index);
            }
        },
    )
    .await?;
    if summary.indexed > 0 {
        println!("Indexed {} messages for search.", summary.indexed);
    }
    if summary.undecided_folders > 0 {
        println!(
            "{} folders on the server are not archived because nobody has decided about them \
             (marked [?] by `imapbro info`); use `imapbro select`, with --remove to decline.",
            summary.undecided_folders
        );
    }
    Ok(exit_code(
        clean && summary.failures == 0 && summary.passed_over == 0,
    ))
}

/// Why an account is passed over by a sync of ImapBro Home.
const NO_PLACE: &str = "ImapBro Home archives up to 4 mailboxes on one computer and this one \
     came after them; what is archived of it stays and can be read, exported and restored. \
     ImapBro Pro has no such limit (`imapbro license`)";

/// Says which edition this computer runs and which mailboxes it archives.
fn license_status() -> Result<ExitCode> {
    print_edition(&license::state());
    let places = license::known_places();
    if places.is_pro() {
        println!("Mailboxes on this computer: {}", places.mailboxes());
    } else {
        println!(
            "Mailboxes on this computer: {} of {HOME_MAILBOXES}",
            places.mailboxes().min(HOME_MAILBOXES)
        );
    }
    for (position, held) in places.all().iter().enumerate() {
        println!(
            "  {}  ({}){}",
            held.mailbox,
            held.archives.join(", "),
            if places.is_pro() || position < HOME_MAILBOXES {
                ""
            } else {
                "  not archived: beyond the mailboxes of ImapBro Home"
            }
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn print_edition(state: &license::State) {
    match state {
        license::State::Home => println!(
            "ImapBro Home: no license key; up to {HOME_MAILBOXES} mailboxes on this computer."
        ),
        license::State::Pro {
            key_end,
            activated_at,
            checked_at,
        } => println!(
            "ImapBro Pro: license key ending in {key_end}, activated {}, last confirmed {}.",
            local_time(Some(*activated_at)),
            local_time(Some(*checked_at))
        ),
        license::State::Lapsed { key_end, at } => println!(
            "ImapBro Home: the license key ending in {key_end} is no longer valid (the license \
             server said so {}); up to {HOME_MAILBOXES} mailboxes on this computer.",
            local_time(Some(*at))
        ),
    }
}

fn license_activate(key: &str) -> Result<ExitCode> {
    let state = license::activate(key, now()).map_err(|error| match error {
        LicenseError::TooManyComputers => anyhow::anyhow!(
            "{error}; take it off one of them with `imapbro license remove` there, or in the \
             app, and try again"
        ),
        LicenseError::AlreadyActive => anyhow::anyhow!(
            "{error}; `imapbro license remove` takes it off before another is activated"
        ),
        error => error.into(),
    })?;
    print_edition(&state);
    Ok(ExitCode::SUCCESS)
}

/// Asks the license server now. Ends with 1 if this computer has no key
/// that stands.
fn license_check() -> Result<ExitCode> {
    let state = license::check(now())?;
    print_edition(&state);
    Ok(exit_code(state.is_pro()))
}

fn license_remove() -> Result<ExitCode> {
    if license::state() == license::State::Home {
        println!("This computer has no license key.");
        return Ok(ExitCode::SUCCESS);
    }
    license::deactivate().context(
        "the license was not removed; it is removed only once the license server knows, so \
         that the key can be used elsewhere",
    )?;
    println!("The license key was taken off this computer. This is ImapBro Home again.");
    Ok(ExitCode::SUCCESS)
}

/// Indexes what is not indexed yet and says how much that was.
fn index_new_messages(archive: &mut Archive) -> Result<()> {
    let report = archive.index_pending(&mut |progress| {
        eprintln!("  indexing: {}/{}", progress.indexed, progress.to_index);
    })?;
    if report.indexed > 0 {
        println!("Indexed {} messages for search.", report.indexed);
    }
    if report.unreadable > 0 {
        eprintln!(
            "{} messages could not be read from the archive; run `imapbro verify`",
            report.unreadable
        );
    }
    Ok(())
}

fn index(dir: &Path, rebuild: bool) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let clean = report_recovery(&archive);
    if rebuild {
        archive.reset_index()?;
    }
    if archive.unindexed()? == 0 {
        println!("The search index is up to date.");
    } else {
        index_new_messages(&mut archive)?;
    }
    Ok(exit_code(clean))
}

fn local_time(unix_seconds: Option<i64>) -> String {
    unix_seconds
        .and_then(prefs::written)
        .unwrap_or_else(|| "                ".to_owned())
}

fn search(
    dir: &Path,
    input: &str,
    account: Option<i64>,
    folder: Option<&str>,
    limit: u32,
    count_only: bool,
) -> Result<ExitCode> {
    let archive = open(dir)?;
    let mut query = Query::parse(input)?;
    // A day in a query is a day on the user's clock, not in UTC.
    query.since = query.since.and_then(prefs::day_from_utc);
    query.before = query.before.and_then(prefs::day_from_utc);
    query.account = account;
    if let (Some(account), Some(name)) = (account, folder) {
        let found = archive
            .folders(account)?
            .into_iter()
            .find(|folder| folder.path == name || imap::display_name(&folder.path) == name)
            .with_context(|| format!("account {account} has no folder named {name:?}"))?;
        query.folder = Some(found.id);
    }

    let pending = archive.unindexed()?;
    if pending > 0 {
        eprintln!("note: {pending} messages are not indexed yet; run `imapbro index`");
    }
    let total = archive.count(&query)?;
    if count_only {
        println!("{total}");
        return Ok(ExitCode::SUCCESS);
    }
    for hit in archive.search(&query, limit, 0)? {
        let clip = if hit.attachments > 0 { "@" } else { " " };
        println!(
            "{}  {}  {clip} {:<28.28}  {}",
            &hit.hash.to_string()[..12],
            local_time(hit.date),
            hit.from.display(),
            hit.subject.unwrap_or_default()
        );
    }
    println!("{total} messages match.");
    Ok(ExitCode::SUCCESS)
}

fn show(dir: &Path, prefix: &str, eml: Option<&Path>) -> Result<ExitCode> {
    let archive = open(dir)?;
    let hash = match archive.find_messages(prefix)?.as_slice() {
        [] => bail!("no message has an id starting with {prefix:?}"),
        [only] => *only,
        _ => bail!("several messages have an id starting with {prefix:?}; give more of it"),
    };
    let raw = archive.read_message(&hash)?;
    if let Some(path) = eml {
        std::fs::write(path, &raw).with_context(|| format!("cannot write {}", path.display()))?;
        println!("Wrote {} bytes to {}", raw.len(), path.display());
        return Ok(ExitCode::SUCCESS);
    }

    let parsed = message::parse(&raw);
    let people = |list: &[message::Person]| {
        list.iter()
            .map(message::Person::display)
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!("From:    {}", people(&parsed.from));
    println!("To:      {}", people(&parsed.to));
    if !parsed.cc.is_empty() {
        println!("Cc:      {}", people(&parsed.cc));
    }
    println!("Date:    {}", local_time(parsed.date).trim());
    println!("Subject: {}", parsed.subject.unwrap_or_default());
    for name in &parsed.attachments {
        let name = if name.is_empty() { "(unnamed)" } else { name };
        println!("Attachment: {name}");
    }
    println!();
    println!("{}", parsed.text.trim_end());
    Ok(ExitCode::SUCCESS)
}

/// Reads "2026-11-01 14:30" or "2026-11-01" (taken as the end of that day)
/// as the user's clock shows it and returns Unix seconds.
fn parse_local_time(text: &str) -> Result<i64> {
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
        .or_else(|_| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .map(|date| date.and_time(NaiveTime::from_hms_opt(23, 59, 59).expect("valid time")))
        })
        .with_context(|| {
            format!("cannot read {text:?} as a time; use \"2026-11-01\" or \"2026-11-01 14:30\"")
        })?;
    prefs::from_wall(naive).with_context(|| format!("{text} does not exist in the local time zone"))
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
    restore::check_destination(&archive, destination.id)?;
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

/// What an account logs in with: the password from the environment or the
/// one stored, or, for an account signed in to through its provider's page,
/// an access token made from the stored sign-in.
fn login_of(account: &Account) -> Result<Login> {
    if account.auth == AuthKind::OAuth2 {
        return oauth::login_for(account)?.with_context(|| {
            format!(
                "{} is not signed in; sign in again in the app",
                account.username
            )
        });
    }
    if let Ok(password) = std::env::var(PASSWORD_VARIABLE) {
        return Ok(Login::Password(password));
    }
    oauth::login_for(account)?.with_context(|| {
        format!(
            "no stored password for {}; set {PASSWORD_VARIABLE}",
            account.username
        )
    })
}

async fn connect(account: &Account, certificates: CertificateCheck) -> Result<Connection> {
    require_server(account)?;
    let password = login_of(account)?;
    let mut server = Server::for_account(account);
    if account.certificate_pin.is_none() {
        server.certificates = certificates;
    }
    Connection::connect(&server, &account.username, &password)
        .await
        .with_context(|| format!("cannot log in to {}", account.host))
}

fn import(dir: &Path, path: &Path, account_name: &str, folder: Option<&str>) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let clean = report_recovery(&archive);
    let about =
        std::fs::metadata(path).with_context(|| format!("cannot read {}", path.display()))?;
    if about.is_dir() && folder.is_some() {
        bail!(
            "--folder is for an mbox file; a directory's folders are named after its sub-directories"
        );
    }

    // Whatever the case of its letters, as in the app: "Old mail" and
    // "old mail" are one account.
    let accounts = archive.accounts()?;
    let wanted = account_name.to_lowercase();
    let account = match accounts
        .iter()
        .find(|account| account.name.to_lowercase() == wanted)
    {
        Some(account) if account.is_local() => account.id,
        Some(account) => bail!(
            "account {} ({}) is an IMAP account; name a local account to import into",
            account.id,
            account.name
        ),
        None => {
            let id = archive.add_local_account(account_name, now())?;
            println!("Added local account {id}: {account_name}");
            id
        }
    };

    let is_mbox = !about.is_dir();
    let mut progress = |progress: ImportProgress| match progress.stage {
        ImportStage::Reading if is_mbox => {
            eprintln!("  read {} of {} bytes", progress.done, progress.total);
        }
        ImportStage::Reading => eprintln!("  read {}/{} files", progress.done, progress.total),
        ImportStage::Indexing => eprintln!("  indexing: {}/{}", progress.done, progress.total),
    };
    let report = if is_mbox {
        let folder = match folder {
            Some(name) => name.to_owned(),
            None => path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .with_context(|| format!("{} has no name; give --folder", path.display()))?,
        };
        transfer::import_mbox(&mut archive, account, path, &folder, &mut progress)?
    } else {
        transfer::import_eml_dir(&mut archive, account, path, &mut progress)?
    };
    print_import(&report);
    Ok(exit_code(clean && report.failed_count == 0))
}

fn print_import(report: &ImportReport) {
    println!(
        "Imported {} messages into {} folders; {} were already there, {} had been deleted from the archive.",
        report.imported, report.folders, report.already_there, report.skipped_deleted
    );
    for (path, reason) in &report.failed {
        eprintln!("  not imported: {}: {reason}", path.display());
    }
    let unlisted = report.failed_count - report.failed.len() as u64;
    if unlisted > 0 {
        eprintln!("  ... and {unlisted} more");
    }
    if report.failed_count > 0 {
        eprintln!("{} could not be imported.", report.failed_count);
    }
}

fn export(
    dir: &Path,
    destination: &Path,
    account: Option<i64>,
    folder: Option<&str>,
    mbox: bool,
) -> Result<ExitCode> {
    let archive = open(dir)?;
    let clean = report_recovery(&archive);
    let scope = match (account, folder) {
        (None, None) => ExportScope::All,
        (Some(account), None) => ExportScope::Account(account),
        (account, Some(folder)) => ExportScope::Folder(find_folder(&archive, account, folder)?),
    };
    let mut progress = |progress: transfer::ExportProgress| {
        eprintln!("  {}/{}", progress.done, progress.total);
    };
    let report = if mbox {
        transfer::export_mbox(&archive, &scope, destination, &mut progress)?
    } else {
        transfer::export_eml(&archive, &scope, destination, &mut progress)?
    };
    println!(
        "Exported {} messages to {} files in {}",
        report.exported,
        report.files,
        destination.display()
    );
    for (hash, reason) in &report.failed {
        eprintln!("  not exported: message {hash}: {reason}");
    }
    let unlisted = report.failed_count - report.failed.len() as u64;
    if unlisted > 0 {
        eprintln!("  ... and {unlisted} more");
    }
    Ok(exit_code(clean && report.failed_count == 0))
}

fn export_imap(
    dir: &Path,
    server: &Server,
    username: &str,
    account: Option<i64>,
    folder: Option<&str>,
    into: Option<String>,
    dry_run: bool,
) -> Result<ExitCode> {
    // Nothing is written to the archive, so a window may have it open.
    let archive = Archive::open_read_only(dir)
        .with_context(|| format!("cannot open archive at {}", dir.display()))?;
    let scope = match (account, folder) {
        (None, None) => ExportScope::All,
        (Some(account), None) => ExportScope::Account(account),
        (account, Some(folder)) => ExportScope::Folder(find_folder(&archive, account, folder)?),
    };
    let password = match std::env::var(PASSWORD_VARIABLE) {
        Ok(password) => password,
        Err(_) => match credentials::load_password(&server.host, server.port, username) {
            Ok(Some(password)) => password,
            _ => ask_password(username)?,
        },
    };
    let request = restore::ExportRequest { scope, into };

    block_on(async {
        let mut connection = Connection::connect(server, username, &password)
            .await
            .with_context(|| format!("cannot log in to {}", server.host))?;
        let plan = restore::plan_export(&archive, &mut connection, &request).await?;
        if plan.folders.is_empty() {
            println!("The archive has no messages for this selection.");
        }
        for folder in &plan.folders {
            println!(
                "{} -> {}{}: {} to send ({} bytes), {} already there",
                folder.source,
                imap::display_name(&folder.destination),
                if folder.destination_exists {
                    ""
                } else {
                    " (new)"
                },
                folder.messages.len(),
                folder.bytes(),
                folder.already_there,
            );
        }
        if dry_run {
            let _ = connection.logout().await;
            return Ok(ExitCode::SUCCESS);
        }

        let outcomes = restore::execute_export(
            &archive,
            &mut connection,
            &plan,
            &mut |folder, progress| {
                eprintln!(
                    "  {}: {}/{}",
                    imap::display_name(&plan.folders[folder].destination),
                    progress.restored,
                    progress.to_restore
                );
            },
            &|| false,
        )
        .await;
        let _ = connection.logout().await;

        let mut clean = true;
        let mut sent = 0;
        for outcome in outcomes {
            let name = imap::display_name(&plan.folders[outcome.folder].destination);
            match outcome.result {
                Ok(report) => {
                    sent += report.restored;
                    clean &= report.failed.is_empty();
                    for failure in &report.failed {
                        eprintln!(
                            "  {name}: message {} was refused: {}",
                            failure.hash, failure.reason
                        );
                    }
                }
                Err(error) => {
                    clean = false;
                    eprintln!("  {name}: {}", imapbro_core::error_chain(&error));
                }
            }
        }
        println!("Exported {sent} messages to {username} on {}", server.host);
        Ok(exit_code(clean))
    })
}

/// The id of the folder `--folder` means: a name within the account, or else
/// a folder id.
fn find_folder(archive: &Archive, account: Option<i64>, wanted: &str) -> Result<i64> {
    let mut folders = Vec::new();
    for known in archive.accounts()? {
        if account.is_none_or(|id| id == known.id) {
            folders.extend(archive.folders(known.id)?);
        }
    }
    let by_name = account.and_then(|_| {
        folders
            .iter()
            .find(|folder| folder.path == wanted || imap::display_name(&folder.path) == wanted)
    });
    let by_id = || {
        let id: i64 = wanted.parse().ok()?;
        folders.iter().find(|folder| folder.id == id)
    };
    match (by_name.or_else(by_id), account) {
        (Some(folder), _) => Ok(folder.id),
        (None, Some(account)) => bail!("account {account} has no folder named {wanted:?}"),
        (None, None) => {
            bail!(
                "the archive has no folder with the id {wanted:?}; give --account to name a folder"
            )
        }
    }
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

fn compact(dir: &Path) -> Result<ExitCode> {
    let mut archive = open(dir)?;
    let clean = report_recovery(&archive);
    let report = archive.compact()?;
    println!(
        "Erased {} deleted messages, rewrote {} pack files, freed {} bytes",
        report.records_removed, report.packs_rewritten, report.bytes_reclaimed
    );
    if report.packs_skipped > 0 {
        eprintln!(
            "{} damaged pack files were left as they are; run `imapbro verify`",
            report.packs_skipped
        );
    }
    Ok(exit_code(clean && report.packs_skipped == 0))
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
