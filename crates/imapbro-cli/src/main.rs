use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use imapbro_core::pack::{PackStore, TailAction};
use imapbro_core::{Archive, PACKS_DIR};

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
        Command::Verify { archive } => verify(&archive),
        Command::Rebuild { archive } => rebuild(&archive),
    }
}

fn cannot_open(archive: &Path) -> String {
    format!("cannot open archive at {}", archive.display())
}

fn init(dir: &Path) -> Result<ExitCode> {
    Archive::create(dir).context("cannot create the archive")?;
    println!("Created archive at {}", dir.display());
    Ok(ExitCode::SUCCESS)
}

fn info(dir: &Path) -> Result<ExitCode> {
    let archive = Archive::open(dir).with_context(|| cannot_open(dir))?;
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
            println!("  [{mark}] {}", folder.path);
        }
    }
    Ok(exit_code(clean))
}

fn verify(dir: &Path) -> Result<ExitCode> {
    // Read-only and without the archive lock, so it can run next to a sync.
    let store = PackStore::open_read_only(dir.join(PACKS_DIR)).with_context(|| cannot_open(dir))?;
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
    let archive = Archive::rebuild(dir).with_context(|| cannot_open(dir))?;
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
