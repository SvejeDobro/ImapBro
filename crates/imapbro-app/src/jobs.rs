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
use futures::channel::oneshot;
use imapbro_core::archive::{Account, ArchiveError, NewAccount, Security};
use imapbro_core::imap::{CertificateCheck, Connection, ImapError, Server, ServerFolder};
use imapbro_core::sync::{self, SyncOptions, Update};
use imapbro_core::{Archive, ContentHash, credentials, error_chain, imap, restore};

use crate::i18n::t;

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
pub fn spawn_sync(dir: PathBuf, only: Option<i64>) -> SyncJob {
    let (sender, updates) = unbounded();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    std::thread::spawn(move || {
        let summary = run_sync(dir, only, stop, &sender);
        let _ = sender.unbounded_send(JobUpdate::Finished(summary));
    });
    SyncJob { updates, cancel }
}

fn run_sync(
    dir: PathBuf,
    only: Option<i64>,
    cancel: Arc<AtomicBool>,
    sender: &UnboundedSender<JobUpdate>,
) -> String {
    let send = |update| {
        let _ = sender.unbounded_send(update);
    };
    let mut archive = match Archive::open(&dir) {
        Ok(archive) => archive,
        Err(ArchiveError::Locked) => {
            return locked();
        }
        Err(error) => {
            return t!(
                "Cannot open the archive: {error}",
                error = error_chain(&error)
            );
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return t!("Cannot start the sync: {error}", error = error),
    };
    let options = SyncOptions {
        cancel,
        ..SyncOptions::default()
    };

    let password = |account: &Account| {
        credentials::load_password(&account.host, account.port, &account.username)
            .map_err(|error| error_chain(&error))?
            .ok_or_else(|| t!("no saved password").to_owned())
    };
    let mut account_name = String::new();
    let mut account_id = 0;
    let result = runtime.block_on(sync::sync_archive(
        &mut archive,
        only,
        &password,
        &options,
        &mut |update| match update {
            Update::AccountStarted(account) => {
                account_name = account.name.clone();
                account_id = account.id;
                send(JobUpdate::Sync(SyncStep::AccountStarted {
                    account: account.id,
                }));
                send(JobUpdate::Status(t!(
                    "{account}: connecting…",
                    account = account_name
                )));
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
            Update::NothingSelected(account) => send(JobUpdate::Problem(t!(
                "{account}: no folder is selected for archiving",
                account = account.name
            ))),
            Update::FolderProgress { folder, progress } => {
                let name = imap::display_name(&folder.path);
                send(JobUpdate::Sync(SyncStep::Folder {
                    account: account_id,
                    folder: name.clone(),
                    fetched: progress.fetched,
                    to_fetch: progress.to_fetch,
                }));
                send(JobUpdate::Status(t!(
                    "{account} / {folder}: {fetched} of {total}",
                    account = account_name,
                    folder = name,
                    fetched = progress.fetched,
                    total = progress.to_fetch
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
            Update::Indexing(progress) => send(JobUpdate::Status(t!(
                "Indexing: {indexed} of {total}",
                indexed = progress.indexed,
                total = progress.to_index
            ))),
        },
    ));

    match result {
        Ok(summary) => {
            let mut text = t!(
                "Synced: {new} new messages, {flags} flag changes, {gone} deleted on the server",
                new = summary.fetched,
                flags = summary.flags_changed,
                gone = summary.gone
            );
            if summary.failures > 0 {
                text.push_str(&t!(" · failed: {count}", count = summary.failures));
            }
            if summary.cancelled {
                text.push_str(t!(" · stopped; the next sync continues from here"));
            }
            text
        }
        Err(error) => t!(
            "The sync was interrupted: {error}",
            error = error_chain(&error)
        ),
    }
}

/// How a check of an account's login ended.
#[derive(Debug, Clone, PartialEq)]
pub enum CheckOutcome {
    /// The login works; these are the folders the server has.
    Works(Vec<ServerFolder>),
    /// The server's certificate cannot be verified; this is its fingerprint.
    /// Trying again with the fingerprint trusts it.
    Untrusted(ContentHash),
    Failed(String),
}

/// What a job says when another process holds the archive.
fn locked() -> String {
    t!("The archive is in use by another ImapBro process; try again later.").to_owned()
}

/// Runs `work` on a thread of its own and hands back what it returns.
pub fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> oneshot::Receiver<T> {
    let (sender, receiver) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver
}

/// Logs in to check that an account works and lists its folders. Nothing is
/// kept. `pin` is the fingerprint of a certificate the user chose to trust.
/// `editing` is the account these are new settings for, if they are not for
/// a new one; its saved password is used when `password` is `None`.
pub fn spawn_check_account(
    dir: PathBuf,
    account: NewAccount,
    password: Option<String>,
    pin: Option<ContentHash>,
    editing: Option<i64>,
) -> oneshot::Receiver<CheckOutcome> {
    in_background(move || run_check_account(dir, account, password, pin, editing))
}

/// The password to use for an account being edited: the one just typed, or
/// the one saved for the account as it was.
fn password_for(typed: Option<String>, old: Option<&Account>) -> Result<String, String> {
    if let Some(typed) = typed {
        return Ok(typed);
    }
    let saved = old.and_then(|old| {
        credentials::load_password(&old.host, old.port, &old.username)
            .ok()
            .flatten()
    });
    saved.ok_or_else(|| t!("No password is saved for the account; enter it.").to_owned())
}

/// Why a login did not work, in the user's words.
fn login_problem(error: &ImapError) -> String {
    match error {
        ImapError::LoginRefused(_) => {
            t!("The server refused the login. Check the address and the password.").to_owned()
        }
        ImapError::Connect { host, port, .. } | ImapError::Timeout { host, port } => {
            t!(
                "Cannot connect to {host}:{port}. Check the server name and the port.",
                host = host,
                port = port
            )
        }
        ImapError::InvalidHostName(_) => t!("The server name is not valid.").to_owned(),
        ImapError::StartTlsRefused(_) => {
            t!("The server does not support STARTTLS on that port.").to_owned()
        }
        other => t!("Login failed: {error}", error = error_chain(other)),
    }
}

fn is_same_account(known: &Account, account: &NewAccount) -> bool {
    known.host.eq_ignore_ascii_case(&account.host)
        && known.port == account.port
        && known.username == account.username
}

/// What is said about an account the archive already has.
fn duplicate() -> String {
    t!("The archive already has an account for that address on that server.").to_owned()
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| t!("Cannot start the connection: {error}", error = error))
}

/// The folders of a server that can hold mail, after a login.
async fn list_folders(
    server: &Server,
    username: &str,
    password: &str,
) -> Result<Vec<ServerFolder>, ImapError> {
    let mut connection = Connection::connect(server, username, password).await?;
    let listed = connection.list_folders().await;
    let _ = connection.logout().await;
    Ok(listed?
        .into_iter()
        .filter(|folder| folder.selectable)
        .collect())
}

fn run_check_account(
    dir: PathBuf,
    account: NewAccount,
    password: Option<String>,
    pin: Option<ContentHash>,
    editing: Option<i64>,
) -> CheckOutcome {
    let failed = CheckOutcome::Failed;
    let known = match Archive::open_read_only(&dir).and_then(|archive| archive.accounts()) {
        Ok(known) => known,
        Err(error) => {
            return failed(t!(
                "Cannot read the archive: {error}",
                error = error_chain(&error)
            ));
        }
    };
    let taken = known
        .iter()
        .any(|known| Some(known.id) != editing && is_same_account(known, &account));
    if taken {
        return failed(duplicate());
    }
    let old = known.iter().find(|known| Some(known.id) == editing);
    let password = match password_for(password, old) {
        Ok(password) => password,
        Err(problem) => return failed(problem),
    };
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(problem) => return failed(problem),
    };
    let server = Server {
        host: account.host.clone(),
        port: account.port,
        security: account.security,
        certificates: match pin {
            Some(pin) => CertificateCheck::Pinned(pin),
            None => CertificateCheck::Verify,
        },
    };
    runtime.block_on(async {
        match list_folders(&server, &account.username, &password).await {
            Ok(folders) => CheckOutcome::Works(folders),
            // Most likely a certificate the system does not trust. Read it,
            // and let the user decide about it.
            Err(ImapError::Tls(_)) if pin.is_none() && account.security != Security::Plain => {
                match imap::probe_certificate(&server).await {
                    Ok(fingerprint) => CheckOutcome::Untrusted(fingerprint),
                    Err(_) => {
                        failed(t!("Cannot establish a secure connection to the server.").to_owned())
                    }
                }
            }
            Err(error) => failed(login_problem(&error)),
        }
    })
}

/// Adds an account whose login was checked: stores its password, adds it to
/// the archive and records its folders, each with the user's decision about
/// archiving it.
pub fn spawn_add_account(
    dir: PathBuf,
    account: NewAccount,
    password: String,
    pin: Option<ContentHash>,
    folders: Vec<(ServerFolder, bool)>,
) -> oneshot::Receiver<Result<(), String>> {
    in_background(move || run_add_account(dir, account, password, pin, folders))
}

fn open_for_writing(dir: &PathBuf) -> Result<Archive, String> {
    Archive::open(dir).map_err(|error| match error {
        ArchiveError::Locked => locked(),
        error => t!(
            "Cannot open the archive: {error}",
            error = error_chain(&error)
        ),
    })
}

fn run_add_account(
    dir: PathBuf,
    account: NewAccount,
    password: String,
    pin: Option<ContentHash>,
    folders: Vec<(ServerFolder, bool)>,
) -> Result<(), String> {
    let mut archive = open_for_writing(&dir)?;
    let known = archive.accounts().map_err(|error| error_chain(&error))?;
    if known.iter().any(|known| is_same_account(known, &account)) {
        return Err(duplicate());
    }
    credentials::store_password(&account.host, account.port, &account.username, &password)
        .map_err(|error| {
            t!(
                "Cannot save the password: {error}",
                error = error_chain(&error)
            )
        })?;
    (|| -> Result<(), ArchiveError> {
        let id = archive.add_account(account, imapbro_core::archive::now())?;
        if pin.is_some() {
            archive.pin_certificate(id, pin)?;
        }
        for (folder, archived) in &folders {
            let folder = archive.see_folder(
                id,
                &folder.name,
                folder.delimiter.as_deref(),
                folder.special_use,
            )?;
            archive.select_folder(folder, *archived)?;
        }
        Ok(())
    })()
    .map_err(|error| {
        t!(
            "The account was not added: {error}",
            error = error_chain(&error)
        )
    })
}

/// Saves new settings for an account whose login with them was checked: its
/// name, its server and, if one was typed, its password.
pub fn spawn_update_account(
    dir: PathBuf,
    id: i64,
    account: NewAccount,
    password: Option<String>,
    pin: Option<ContentHash>,
) -> oneshot::Receiver<Result<(), String>> {
    in_background(move || run_update_account(dir, id, account, password, pin))
}

fn run_update_account(
    dir: PathBuf,
    id: i64,
    account: NewAccount,
    password: Option<String>,
    pin: Option<ContentHash>,
) -> Result<(), String> {
    let mut archive = open_for_writing(&dir)?;
    let known = archive.accounts().map_err(|error| error_chain(&error))?;
    let Some(old) = known.iter().find(|known| known.id == id) else {
        return Err(t!("The account is no longer in the archive.").to_owned());
    };
    if known
        .iter()
        .any(|known| known.id != id && is_same_account(known, &account))
    {
        return Err(duplicate());
    }
    // The password is kept under the server it is for, so it moves with it.
    let moved = !old.host.eq_ignore_ascii_case(&account.host) || old.port != account.port;
    if password.is_some() || moved {
        let password = password_for(password, Some(old))?;
        credentials::store_password(&account.host, account.port, &old.username, &password)
            .map_err(|error| {
                t!(
                    "Cannot save the password: {error}",
                    error = error_chain(&error)
                )
            })?;
    }
    let saved = (|| -> Result<(), ArchiveError> {
        archive.update_account(
            id,
            &account.name,
            &account.host,
            account.port,
            account.security,
        )?;
        if old.certificate_pin != pin {
            archive.pin_certificate(id, pin)?;
        }
        Ok(())
    })();
    saved.map_err(|error| {
        t!(
            "The account was not saved: {error}",
            error = error_chain(&error)
        )
    })?;
    if moved {
        let _ = credentials::delete_password(&old.host, old.port, &old.username);
    }
    Ok(())
}

/// Removes an account from the archive, with the messages no other account
/// has, erases them from the disk and forgets the account's password.
/// Returns what to tell the user.
pub fn spawn_remove_account(dir: PathBuf, id: i64) -> oneshot::Receiver<Result<String, String>> {
    in_background(move || run_remove_account(dir, id))
}

fn run_remove_account(dir: PathBuf, id: i64) -> Result<String, String> {
    let mut archive = open_for_writing(&dir)?;
    let known = archive.accounts().map_err(|error| error_chain(&error))?;
    let Some(account) = known.into_iter().find(|known| known.id == id) else {
        return Err(t!("The account is no longer in the archive.").to_owned());
    };
    archive.remove_account(id).map_err(|error| {
        t!(
            "The account was not removed: {error}",
            error = error_chain(&error)
        )
    })?;
    let _ = credentials::delete_password(&account.host, account.port, &account.username);
    // Removing takes the mail out of the archive; this takes it off the disk.
    match archive.compact() {
        Ok(report) => Ok(t!(
            "The account {name} was removed; {size} freed on the disk.",
            name = account.name,
            size = format!("{} KB", report.bytes_reclaimed.div_ceil(1000))
        )),
        Err(error) => Ok(t!(
            "The account {name} was removed, but its mail is still on the disk: {error}",
            name = account.name,
            error = error_chain(&error)
        )),
    }
}

/// Asks an account's server which folders it has now and records the ones the
/// archive did not know. They stay undecided. Returns how many were new.
pub fn spawn_refresh_folders(
    dir: PathBuf,
    account: i64,
) -> oneshot::Receiver<Result<usize, String>> {
    in_background(move || run_refresh_folders(dir, account))
}

fn run_refresh_folders(dir: PathBuf, account: i64) -> Result<usize, String> {
    let mut archive = open_for_writing(&dir)?;
    let accounts = archive.accounts().map_err(|error| error_chain(&error))?;
    let Some(account) = accounts.iter().find(|known| known.id == account) else {
        return Err(t!("The account is no longer in the archive.").to_owned());
    };
    let password = credentials::load_password(&account.host, account.port, &account.username)
        .map_err(|error| error_chain(&error))?
        .ok_or_else(|| t!("The account has no saved password.").to_owned())?;
    let server = Server::for_account(account);
    let listed = runtime()?
        .block_on(list_folders(&server, &account.username, &password))
        .map_err(|error| login_problem(&error))?;
    let known = archive
        .folders(account.id)
        .map_err(|error| error_chain(&error))?;
    let mut new = 0;
    for folder in &listed {
        if !known.iter().any(|known| known.path == folder.name) {
            new += 1;
        }
        archive
            .see_folder(
                account.id,
                &folder.name,
                folder.delimiter.as_deref(),
                folder.special_use,
            )
            .map_err(|error| error_chain(&error))?;
    }
    Ok(new)
}

/// Records which folders are archived and which are not.
pub fn save_folder_choices(dir: &PathBuf, choices: &[(i64, bool)]) -> Result<(), String> {
    let mut archive = open_for_writing(dir)?;
    choices
        .iter()
        .try_for_each(|(folder, archived)| archive.select_folder(*folder, *archived))
        .map_err(|error| {
            t!(
                "The selection was not saved: {error}",
                error = error_chain(&error)
            )
        })
}

/// What a move of the archive to another directory has got to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveStep {
    Copied {
        copied: u64,
        total: u64,
    },
    /// The copy is written and is being read back.
    Checking,
    /// `Ok` means a whole, checked copy is at the destination. The original
    /// is untouched either way; removing it is the caller's next step.
    Done(Result<(), String>),
}

/// Copies the archive to `destination` and checks the copy.
pub fn spawn_move_archive(dir: PathBuf, destination: PathBuf) -> UnboundedReceiver<MoveStep> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let done = run_move_archive(&dir, &destination, &sender);
        if done.is_err() {
            // Whatever was written there is ours and is no use to anyone.
            let _ = Archive::remove_files(&destination);
            let _ = std::fs::remove_dir(&destination);
        }
        let _ = sender.unbounded_send(MoveStep::Done(done));
    });
    receiver
}

fn run_move_archive(
    dir: &PathBuf,
    destination: &PathBuf,
    sender: &UnboundedSender<MoveStep>,
) -> Result<(), String> {
    // Held to the end, so that nothing is written to the original meanwhile.
    let archive = open_for_writing(dir)?;
    archive
        .copy_to(destination, &mut |copied, total| {
            let _ = sender.unbounded_send(MoveStep::Copied { copied, total });
        })
        .map_err(|error| t!("Copying failed: {error}", error = error_chain(&error)))?;
    let _ = sender.unbounded_send(MoveStep::Checking);
    let unusable = |error: ArchiveError| {
        t!(
            "The copy is not valid: {error}",
            error = error_chain(&error)
        )
    };
    let copy = Archive::open(destination).map_err(unusable)?;
    let verified = copy
        .packs()
        .verify()
        .map_err(|error| t!("Cannot read the copy: {error}", error = error_chain(&error)))?;
    if !verified.is_ok() || !copy.replay_report().problems.is_empty() {
        return Err(
            t!("The copy differs from the original; the archive was not moved.").to_owned(),
        );
    }
    if copy.stats().map_err(unusable)? != archive.stats().map_err(unusable)? {
        return Err(t!(
            "The copy does not have everything the original has; the archive was not moved."
        )
        .to_owned());
    }
    Ok(())
}

/// How far a check of the archive has got, or how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyStep {
    Read { read: u64, total: u64 },
    Done(Result<String, String>),
}

/// Reads every record of the archive and checks it against its hash.
pub fn spawn_verify(dir: PathBuf) -> UnboundedReceiver<VerifyStep> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let done = run_verify(&dir, &sender);
        let _ = sender.unbounded_send(VerifyStep::Done(done));
    });
    receiver
}

fn run_verify(dir: &PathBuf, sender: &UnboundedSender<VerifyStep>) -> Result<String, String> {
    {
        let archive = Archive::open_read_only(dir).map_err(|error| {
            t!(
                "Cannot open the archive: {error}",
                error = error_chain(&error)
            )
        })?;
        let report = archive
            .packs()
            .verify_with(&mut |read, total| {
                let _ = sender.unbounded_send(VerifyStep::Read { read, total });
            })
            .map_err(|error| t!("The check failed: {error}", error = error_chain(&error)))?;
        if report.is_ok() {
            Ok(t!(
                "The archive is intact: records checked: {records}, pack files: {packs}.",
                records = report.records,
                packs = report.packs
            ))
        } else {
            Err(t!(
                "Damaged records: {count}. Run `imapbro verify` for details; the next sync \
                 can bring back messages that are still on the server.",
                count = report.problems.len()
            ))
        }
    }
}

/// Deletes a message from the archive and erases it from the pack files.
pub fn spawn_delete(dir: PathBuf, hashes: Vec<ContentHash>) -> UnboundedReceiver<JobUpdate> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let _ = sender.unbounded_send(JobUpdate::Finished(run_delete(dir, hashes)));
    });
    receiver
}

fn run_delete(dir: PathBuf, hashes: Vec<ContentHash>) -> String {
    let mut archive = match Archive::open(&dir) {
        Ok(archive) => archive,
        Err(ArchiveError::Locked) => {
            return locked();
        }
        Err(error) => {
            return t!(
                "Cannot open the archive: {error}",
                error = error_chain(&error)
            );
        }
    };
    let several = hashes.len() > 1;
    for hash in &hashes {
        match archive.delete_message(hash, imapbro_core::archive::now()) {
            // Gone already, by another window or the command line.
            Ok(()) | Err(ArchiveError::UnknownMessage(_)) => {}
            Err(error) => {
                return t!(
                    "The message was not deleted: {error}",
                    error = error_chain(&error)
                );
            }
        }
    }
    // Deleting takes the message out of the archive; this takes it off the disk.
    match archive.compact() {
        Ok(report) if report.packs_skipped == 0 && several => t!(
            "Messages permanently deleted: {count}; {size} KB freed.",
            count = hashes.len(),
            size = report.bytes_reclaimed.div_ceil(1000)
        ),
        Ok(report) if report.packs_skipped == 0 => t!(
            "The message was permanently deleted; {size} KB freed.",
            size = report.bytes_reclaimed.div_ceil(1000)
        ),
        Ok(_) => t!(
            "The message was deleted from the archive, but a pack file is damaged, so its \
             content was not removed from the disk; run `imapbro verify`."
        )
        .to_owned(),
        Err(error) => t!(
            "The message was deleted from the archive but not removed from the disk: {error}",
            error = error_chain(&error)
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
            return locked();
        }
        Err(error) => {
            return t!(
                "Cannot open the archive: {error}",
                error = error_chain(&error)
            );
        }
    };
    let accounts = match archive.accounts() {
        Ok(accounts) => accounts,
        Err(error) => {
            return t!(
                "Cannot read the archive: {error}",
                error = error_chain(&error)
            );
        }
    };
    let Some(destination) = accounts
        .iter()
        .find(|account| account.id == request.destination_account)
    else {
        return t!("The destination account is no longer in the archive.").to_owned();
    };
    let password = match credentials::load_password(
        &destination.host,
        destination.port,
        &destination.username,
    ) {
        Ok(Some(password)) => password,
        Ok(None) => return t!("{account}: no saved password.", account = destination.name),
        Err(error) => return format!("{}: {}", destination.name, error_chain(&error)),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return t!("Cannot start the restore: {error}", error = error),
    };

    runtime.block_on(async {
        send(JobUpdate::Status(t!(
            "{account}: connecting…",
            account = destination.name
        )));
        let server = imap::Server::for_account(destination);
        let mut connection =
            match imap::Connection::connect(&server, &destination.username, &password).await {
                Ok(connection) => connection,
                Err(error) => return format!("{}: {}", destination.name, error_chain(&error)),
            };
        send(JobUpdate::Status(
            t!("Comparing the archive with the server…").to_owned(),
        ));
        let plan = match restore::plan(&archive, &mut connection, &request).await {
            Ok(plan) => plan,
            Err(error) => {
                return t!(
                    "Cannot work out the plan: {error}",
                    error = error_chain(&error)
                );
            }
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
            return t!(
                "The plan is ready: {total} messages to restore.",
                total = total
            );
        }

        let outcomes = restore::execute(
            &mut archive,
            &mut connection,
            &plan,
            &mut |folder, progress| {
                send(JobUpdate::Status(t!(
                    "{folder}: {restored} of {total}",
                    folder = imap::display_name(&folder.destination),
                    restored = progress.restored,
                    total = progress.to_restore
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
                        send(JobUpdate::Problem(t!(
                            "{folder}: the server refused a message: {reason}",
                            folder = name,
                            reason = failure.reason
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
        let mut text = t!("Messages restored: {restored}", restored = restored);
        if refused > 0 {
            text.push_str(&t!(" · refused: {count}", count = refused));
        }
        if failed_folders > 0 {
            text.push_str(&t!(
                " · folders with errors: {count} (run again to continue)",
                count = failed_folders
            ));
        }
        text
    })
}
