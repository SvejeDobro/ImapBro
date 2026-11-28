//! Work that changes the archive, run away from the window's thread.
//!
//! The window browses through a read-only archive. A job opens the archive for
//! writing on a thread of its own, for as long as it runs, and reports back
//! through a channel. While no job runs, nothing holds the archive's lock, so
//! the command-line tool can use the archive next to an open window.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use imapbro_core::archive::{Account, ArchiveError};
use imapbro_core::sync::{self, SyncOptions, Update};
use imapbro_core::{Archive, ContentHash, credentials, error_chain, imap, restore};

/// What a running job tells the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobUpdate {
    /// What the job is doing right now.
    Status(String),
    /// Something that went wrong without stopping the job.
    Problem(String),
    /// A step of a sync, for the progress panel.
    Sync(SyncStep),
    /// The restore plan a restore job worked out.
    Plan(Vec<PlanRow>),
    /// The job is over; the text sums it up.
    Finished(String),
}

/// What a sync has just done, account by account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncStep {
    AccountStarted {
        account: i64,
    },
    /// How far the download of one folder has got.
    Folder {
        account: i64,
        folder: String,
        fetched: u64,
        to_fetch: u64,
    },
    FolderDone {
        account: i64,
        folder: String,
        new: u64,
    },
    AccountFailed {
        account: i64,
        error: String,
    },
    AccountDone {
        account: i64,
    },
}

/// A sync that is running.
pub struct SyncJob {
    pub updates: UnboundedReceiver<JobUpdate>,
    /// Set to true to stop the sync after the batch it is on.
    pub cancel: Arc<AtomicBool>,
}

/// Starts a sync of every account of the archive.
pub fn spawn_sync(dir: PathBuf) -> SyncJob {
    let (sender, updates) = unbounded();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    std::thread::spawn(move || {
        let summary = run_sync(dir, stop, &sender);
        let _ = sender.unbounded_send(JobUpdate::Finished(summary));
    });
    SyncJob { updates, cancel }
}

fn run_sync(dir: PathBuf, cancel: Arc<AtomicBool>, sender: &UnboundedSender<JobUpdate>) -> String {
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
    let options = SyncOptions {
        cancel,
        ..SyncOptions::default()
    };

    let password = |account: &Account| {
        credentials::load_password(&account.host, account.port, &account.username)
            .map_err(|error| error_chain(&error))?
            .ok_or_else(|| "nema spremljene lozinke".to_owned())
    };
    let mut account_name = String::new();
    let mut account_id = 0;
    let result = runtime.block_on(sync::sync_archive(
        &mut archive,
        None,
        &password,
        &options,
        &mut |update| match update {
            Update::AccountStarted(account) => {
                account_name = account.name.clone();
                account_id = account.id;
                send(JobUpdate::Sync(SyncStep::AccountStarted {
                    account: account.id,
                }));
                send(JobUpdate::Status(format!("{account_name}: spajanje…")));
            }
            Update::AccountFailed { account, error } => {
                send(JobUpdate::Sync(SyncStep::AccountFailed {
                    account: account.id,
                    error: error.clone(),
                }));
                send(JobUpdate::Problem(format!("{}: {error}", account.name)));
            }
            Update::AccountFinished(account) => {
                send(JobUpdate::Sync(SyncStep::AccountDone {
                    account: account.id,
                }));
            }
            Update::NothingSelected(account) => send(JobUpdate::Problem(format!(
                "{}: nijedna mapa nije odabrana za arhiviranje",
                account.name
            ))),
            Update::FolderProgress { folder, progress } => {
                let name = imap::display_name(&folder.path);
                send(JobUpdate::Sync(SyncStep::Folder {
                    account: account_id,
                    folder: name.clone(),
                    fetched: progress.fetched,
                    to_fetch: progress.to_fetch,
                }));
                send(JobUpdate::Status(format!(
                    "{account_name} / {name}: {} od {}",
                    progress.fetched, progress.to_fetch
                )));
            }
            Update::FolderFinished { folder, report } => {
                let name = imap::display_name(&folder.path);
                send(JobUpdate::Sync(SyncStep::FolderDone {
                    account: account_id,
                    folder: name.clone(),
                    new: report.fetched,
                }));
                send(JobUpdate::Status(format!("{account_name} / {name}")));
            }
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
            if summary.cancelled {
                text.push_str(" · prekinuto; sljedeća sinkronizacija nastavlja odavde");
            }
            text
        }
        Err(error) => format!("Sinkronizacija je prekinuta: {}", error_chain(&error)),
    }
}

/// Deletes a message from the archive and erases it from the pack files.
pub fn spawn_delete(dir: PathBuf, hash: ContentHash) -> UnboundedReceiver<JobUpdate> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let _ = sender.unbounded_send(JobUpdate::Finished(run_delete(dir, hash)));
    });
    receiver
}

fn run_delete(dir: PathBuf, hash: ContentHash) -> String {
    let mut archive = match Archive::open(&dir) {
        Ok(archive) => archive,
        Err(ArchiveError::Locked) => {
            return "Arhivu trenutno koristi drugi ImapBro proces; pokušajte kasnije.".to_owned();
        }
        Err(error) => return format!("Arhivu nije moguće otvoriti: {}", error_chain(&error)),
    };
    if let Err(error) = archive.delete_message(&hash, imapbro_core::archive::now()) {
        return format!("Poruka nije izbrisana: {}", error_chain(&error));
    }
    // Deleting takes the message out of the archive; this takes it off the disk.
    match archive.compact() {
        Ok(report) if report.packs_skipped == 0 => format!(
            "Poruka je trajno izbrisana; oslobođeno {} KB.",
            report.bytes_reclaimed.div_ceil(1000)
        ),
        Ok(_) => "Poruka je izbrisana iz arhive, ali jedna pack datoteka je oštećena pa \
                  njezin sadržaj nije uklonjen s diska; pokrenite `imapbro verify`."
            .to_owned(),
        Err(error) => format!(
            "Poruka je izbrisana iz arhive, ali nije uklonjena s diska: {}",
            error_chain(&error)
        ),
    }
}

/// One line of a restore plan, for showing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRow {
    pub source: String,
    pub destination: String,
    pub new_folder: bool,
    pub to_restore: u64,
    pub bytes: u64,
    pub already_there: u64,
}

/// Plans a restore and, if `execute` is set, carries it out. The plan is sent
/// as [`JobUpdate::Plan`] either way.
pub fn spawn_restore(
    dir: PathBuf,
    request: restore::Request,
    execute: bool,
) -> UnboundedReceiver<JobUpdate> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let summary = run_restore(dir, request, execute, &sender);
        let _ = sender.unbounded_send(JobUpdate::Finished(summary));
    });
    receiver
}

fn run_restore(
    dir: PathBuf,
    request: restore::Request,
    execute: bool,
    sender: &UnboundedSender<JobUpdate>,
) -> String {
    let send = |update| {
        let _ = sender.unbounded_send(update);
    };
    // Planning only reads; the archive is locked just for the real thing.
    let opened = if execute {
        Archive::open(&dir)
    } else {
        Archive::open_read_only(&dir)
    };
    let mut archive = match opened {
        Ok(archive) => archive,
        Err(ArchiveError::Locked) => {
            return "Arhivu trenutno koristi drugi ImapBro proces; pokušajte kasnije.".to_owned();
        }
        Err(error) => return format!("Arhivu nije moguće otvoriti: {}", error_chain(&error)),
    };
    let accounts = match archive.accounts() {
        Ok(accounts) => accounts,
        Err(error) => return format!("Arhivu nije moguće čitati: {}", error_chain(&error)),
    };
    let Some(destination) = accounts
        .iter()
        .find(|account| account.id == request.destination_account)
    else {
        return "Odredišni račun više ne postoji u arhivi.".to_owned();
    };
    let password = match credentials::load_password(
        &destination.host,
        destination.port,
        &destination.username,
    ) {
        Ok(Some(password)) => password,
        Ok(None) => return format!("{}: nema spremljene lozinke.", destination.name),
        Err(error) => return format!("{}: {}", destination.name, error_chain(&error)),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return format!("Vraćanje nije moguće pokrenuti: {error}"),
    };

    runtime.block_on(async {
        send(JobUpdate::Status(format!(
            "{}: spajanje…",
            destination.name
        )));
        let server = imap::Server::for_account(destination);
        let mut connection =
            match imap::Connection::connect(&server, &destination.username, &password).await {
                Ok(connection) => connection,
                Err(error) => return format!("{}: {}", destination.name, error_chain(&error)),
            };
        send(JobUpdate::Status(
            "Uspoređujem arhivu s poslužiteljem…".to_owned(),
        ));
        let plan = match restore::plan(&archive, &mut connection, &request).await {
            Ok(plan) => plan,
            Err(error) => return format!("Plan nije moguće izraditi: {}", error_chain(&error)),
        };
        let rows: Vec<PlanRow> = plan
            .folders
            .iter()
            .map(|folder| PlanRow {
                source: imap::display_name(&folder.source.path),
                destination: imap::display_name(&folder.destination),
                new_folder: !folder.destination_exists,
                to_restore: folder.messages.len() as u64,
                bytes: folder.bytes(),
                already_there: folder.already_there,
            })
            .collect();
        let total: u64 = rows.iter().map(|row| row.to_restore).sum();
        send(JobUpdate::Plan(rows));
        if !execute {
            let _ = connection.logout().await;
            return format!("Plan je spreman: {total} poruka za vraćanje.");
        }

        let outcomes = restore::execute(
            &mut archive,
            &mut connection,
            &plan,
            &mut |folder, progress| {
                send(JobUpdate::Status(format!(
                    "{}: {} od {}",
                    imap::display_name(&folder.destination),
                    progress.restored,
                    progress.to_restore
                )));
            },
        )
        .await;
        let _ = connection.logout().await;

        let (mut restored, mut refused, mut failed_folders) = (0, 0, 0);
        for outcome in outcomes {
            let name = imap::display_name(&plan.folders[outcome.folder].destination);
            match outcome.result {
                Ok(report) => {
                    restored += report.restored;
                    refused += report.failed.len();
                    for failure in report.failed.iter().take(5) {
                        send(JobUpdate::Problem(format!(
                            "{name}: poslužitelj je odbio poruku: {}",
                            failure.reason
                        )));
                    }
                }
                Err(error) => {
                    failed_folders += 1;
                    send(JobUpdate::Problem(format!(
                        "{name}: {}",
                        error_chain(&error)
                    )));
                }
            }
        }
        let mut text = format!("Vraćeno poruka: {restored}");
        if refused > 0 {
            text.push_str(&format!(" · odbijeno: {refused}"));
        }
        if failed_folders > 0 {
            text.push_str(&format!(
                " · mapa s greškom: {failed_folders} (pokrenite ponovno za nastavak)"
            ));
        }
        text
    })
}
