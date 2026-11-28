//! Work that changes the archive, run away from the window's thread.
//!
//! The window browses through a read-only archive. A job opens the archive for
//! writing on a thread of its own, for as long as it runs, and reports back
//! through a channel. While no job runs, nothing holds the archive's lock, so
//! the command-line tool can use the archive next to an open window.

use std::path::PathBuf;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use imapbro_core::archive::{Account, ArchiveError};
use imapbro_core::sync::{self, SyncOptions, Update};
use imapbro_core::{Archive, credentials, error_chain, imap};

/// What a running job tells the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobUpdate {
    /// What the job is doing right now.
    Status(String),
    /// Something that went wrong without stopping the job.
    Problem(String),
    /// The job is over; the text sums it up.
    Finished(String),
}

/// Starts a sync of every account of the archive.
pub fn spawn_sync(dir: PathBuf) -> UnboundedReceiver<JobUpdate> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let summary = run_sync(dir, &sender);
        let _ = sender.unbounded_send(JobUpdate::Finished(summary));
    });
    receiver
}

fn run_sync(dir: PathBuf, sender: &UnboundedSender<JobUpdate>) -> String {
    let send = |update| {
        let _ = sender.unbounded_send(update);
    };
    let mut archive = match Archive::open(&dir) {
        Ok(archive) => archive,
        Err(ArchiveError::Locked) => {
            return "Arhivu trenutno koristi drugi ImapBro proces; pokušajte kasnije.".to_owned();
        }
        Err(error) => return format!("Arhivu nije moguće otvoriti: {}", error_chain(&error)),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return format!("Sinkronizaciju nije moguće pokrenuti: {error}"),
    };

    let password = |account: &Account| {
        credentials::load_password(&account.host, account.port, &account.username)
            .map_err(|error| error_chain(&error))?
            .ok_or_else(|| "nema spremljene lozinke".to_owned())
    };
    let mut account_name = String::new();
    let result = runtime.block_on(sync::sync_archive(
        &mut archive,
        None,
        &password,
        &SyncOptions::default(),
        &mut |update| match update {
            Update::AccountStarted(account) => {
                account_name = account.name.clone();
                send(JobUpdate::Status(format!("{account_name}: spajanje…")));
            }
            Update::AccountFailed { account, error } => {
                send(JobUpdate::Problem(format!("{}: {error}", account.name)));
            }
            Update::NothingSelected(account) => send(JobUpdate::Problem(format!(
                "{}: nijedna mapa nije odabrana za arhiviranje",
                account.name
            ))),
            Update::FolderProgress { folder, progress } => send(JobUpdate::Status(format!(
                "{account_name} / {}: {} od {}",
                imap::display_name(&folder.path),
                progress.fetched,
                progress.to_fetch
            ))),
            Update::FolderFinished { folder, .. } => send(JobUpdate::Status(format!(
                "{account_name} / {}",
                imap::display_name(&folder.path)
            ))),
            Update::FolderFailed { folder, error } => send(JobUpdate::Problem(format!(
                "{account_name} / {}: {error}",
                imap::display_name(&folder.path)
            ))),
            Update::Indexing(progress) => send(JobUpdate::Status(format!(
                "Indeksiranje: {} od {}",
                progress.indexed, progress.to_index
            ))),
        },
    ));

    match result {
        Ok(summary) => {
            let mut text = format!(
                "Sinkronizirano: {} novih poruka, {} promjena oznaka, {} obrisano na poslužitelju",
                summary.fetched, summary.flags_changed, summary.gone
            );
            if summary.failures > 0 {
                text.push_str(&format!(" · neuspjelo: {}", summary.failures));
            }
            text
        }
        Err(error) => format!("Sinkronizacija je prekinuta: {}", error_chain(&error)),
    }
}
