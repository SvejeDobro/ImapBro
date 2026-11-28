use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use imapbro_core::PACKS_DIR;
use imapbro_core::pack::PackStore;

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
    /// Read every stored record and check it against its hash
    Verify {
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
        Command::Verify { archive } => verify(archive),
    }
}

fn verify(archive: PathBuf) -> Result<ExitCode> {
    let packs = archive.join(PACKS_DIR);
    let store = PackStore::open_read_only(&packs)
        .with_context(|| format!("cannot open archive at {}", archive.display()))?;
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
