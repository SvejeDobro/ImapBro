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
use imapbro_core::archive::{Account, ArchiveError, AuthKind, NewAccount, Security};
use imapbro_core::imap::{CertificateCheck, Connection, ImapError, Server, ServerFolder};
use imapbro_core::mailcow::{self, MailcowError, OpenError};
use imapbro_core::sync::{self, SyncOptions, Update};
use imapbro_core::transfer::{
    self, ExportProgress, ExportReport, ExportScope, ImportProgress, ImportReport, ImportStage,
};
use imapbro_core::{Archive, ContentHash, credentials, error_chain, imap, oauth, restore};

use crate::i18n::t;
use crate::log;

/// Writes how a job ended to the app's log.
fn logged<T>(job: &str, done: &Result<T, String>) {
    match done {
        Ok(_) => log::note(job, "done"),
        Err(problem) => log::problem(job, problem),
    }
}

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
    /// How far a restore is: the row of its plan it is on, and how many of
    /// that row's messages are at the destination.
    Restore { folder: usize, restored: u64 },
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
        /// Messages the folder holds on the server.
        in_folder: u64,
    },
    FolderDone {
        account: i64,
        /// Messages the folder holds on the server.
        in_folder: u64,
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
        log::note("sync", &summary);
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
        if let JobUpdate::Problem(problem) = &update {
            log::problem("sync", problem);
        }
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
        Err(error) => return t!("Cannot start archiving: {error}", error = error),
    };
    let stopped = cancel.clone();
    let options = SyncOptions {
        cancel,
        ..SyncOptions::default()
    };

    let password = login_of;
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
                // An account that was on its way when the sync was told to
                // stop may have been cut short: it is not said to be done.
                if !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                    send(JobUpdate::Sync(SyncStep::AccountDone {
                        account: account.id,
                    }));
                }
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
                    in_folder: progress.in_folder,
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
                    in_folder: report.on_server,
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
                "Archived: {new} new messages, {flags} flag changes, {gone} deleted on the server",
                new = summary.fetched,
                flags = summary.flags_changed,
                gone = summary.gone
            );
            if summary.failures > 0 {
                text.push_str(&t!(" · failed: {count}", count = summary.failures));
            }
            if summary.cancelled {
                text.push_str(t!(" · stopped; the next archiving continues from here"));
            }
            text
        }
        // What the system says of a full disk is in the log; the window
        // says what happened and what to do.
        Err(error) if imapbro_core::disk_full(&error) => {
            log::problem("sync", &error_chain(&error));
            t!(
                "The disk with the archive is full, so archiving stopped. What was archived before is safe. Free some space and archive the mail again."
            )
            .to_owned()
        }
        Err(error) => t!(
            "Archiving was interrupted: {error}",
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

/// What a new account logs in with, kept once its folders are chosen.
#[derive(Clone, PartialEq, Eq)]
pub enum Secret {
    Password(String),
    /// The refresh token of a sign-in through the provider's page.
    SignIn(String),
}

/// What a sign-in through the provider's page has to say.
pub enum SignInStep {
    /// The page to open in the browser; the job now waits for it.
    Open(String),
    /// Signed in, and the login to the server works: the token to keep and
    /// the folders the server has.
    Works {
        refresh: String,
        folders: Vec<ServerFolder>,
    },
    Cancelled,
    Failed(String),
}

/// Signs in to the mailbox of `account` on its provider's page and logs in
/// to the server with what that gives. Nothing is kept for a new account;
/// for `editing`, an account the archive has, the new sign-in replaces the
/// stored one. Setting `cancel` ends the wait for the browser.
pub fn spawn_sign_in(
    dir: PathBuf,
    account: NewAccount,
    editing: Option<i64>,
    cancel: Arc<AtomicBool>,
) -> UnboundedReceiver<SignInStep> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let done = run_sign_in(&dir, &account, editing, &cancel, &sender);
        if let SignInStep::Failed(problem) = &done {
            log::problem("sign-in", problem);
        }
        let _ = sender.unbounded_send(done);
    });
    receiver
}

fn run_sign_in(
    dir: &PathBuf,
    account: &NewAccount,
    editing: Option<i64>,
    cancel: &AtomicBool,
    sender: &UnboundedSender<SignInStep>,
) -> SignInStep {
    let failed = SignInStep::Failed;
    let known = match Archive::open_read_only(dir).and_then(|archive| archive.accounts()) {
        Ok(known) => known,
        Err(error) => {
            return failed(t!(
                "Cannot read the archive: {error}",
                error = error_chain(&error)
            ));
        }
    };
    if known
        .iter()
        .any(|known| Some(known.id) != editing && is_same_account(known, account))
    {
        return failed(duplicate());
    }
    let (Some(provider), Some(client)) = (
        oauth::Provider::for_host(&account.host),
        oauth::Client::for_host(&account.host),
    ) else {
        return failed(t!("Signing in on a web page is not set up for this server.").to_owned());
    };
    let flow = match oauth::Flow::start(provider, client, Some(&account.username)) {
        Ok(flow) => flow.pages(oauth::Pages {
            done: crate::brand::page(
                t!("You are signed in"),
                t!("You can close this page and return to ImapBro."),
            ),
            failed: crate::brand::page(
                t!("The sign-in was not completed"),
                t!("Nothing was changed. Close this page and try again in ImapBro."),
            ),
        }),
        Err(error) => return failed(sign_in_problem(&error)),
    };
    let _ = sender.unbounded_send(SignInStep::Open(flow.url().to_owned()));
    let tokens = match flow.finish(&|| cancel.load(std::sync::atomic::Ordering::Relaxed)) {
        Ok(tokens) => tokens,
        Err(oauth::OAuthError::Cancelled) => return SignInStep::Cancelled,
        Err(error) => return failed(sign_in_problem(&error)),
    };
    let Some(refresh) = tokens.refresh else {
        return failed(sign_in_problem(&oauth::OAuthError::BadAnswer));
    };
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(problem) => return failed(problem),
    };
    let server = Server {
        host: account.host.clone(),
        port: account.port,
        security: account.security,
        certificates: CertificateCheck::Verify,
    };
    let login = imap::Login::Token(tokens.access);
    let folders = match runtime.block_on(list_folders(&server, &account.username, login)) {
        Ok(folders) => folders,
        // The page signs in whoever the user picks there; the server takes
        // the token only for the mailbox it was given for.
        Err(ImapError::LoginRefused(_)) => {
            return failed(t!(
                "The server refused the sign-in. Sign in on the page with the address in the form, {address}, and check that IMAP is allowed for the mailbox.",
                address = account.username
            ));
        }
        Err(error) => return failed(login_problem(&error)),
    };
    if editing.is_some()
        && let Err(error) =
            credentials::store_token(&account.host, account.port, &account.username, &refresh)
    {
        return failed(t!(
            "Cannot save the sign-in: {error}",
            error = error_chain(&error)
        ));
    }
    SignInStep::Works { refresh, folders }
}

/// Why a sign-in on the provider's page did not work, in the user's words.
fn sign_in_problem(error: &oauth::OAuthError) -> String {
    match error {
        oauth::OAuthError::Denied(_) => {
            t!("The sign-in was not allowed on the page in the browser.").to_owned()
        }
        oauth::OAuthError::TimedOut => {
            t!("The sign-in was not finished in the browser in time; try again.").to_owned()
        }
        other => t!("The sign-in failed: {error}", error = error_chain(other)),
    }
}

/// What an account of the archive logs in with, or why it cannot.
fn login_of(account: &Account) -> Result<imap::Login, String> {
    match oauth::login_for(account) {
        Ok(Some(login)) => Ok(login),
        Ok(None) if account.auth == AuthKind::OAuth2 => {
            Err(t!("not signed in; sign in again on the accounts screen").to_owned())
        }
        Ok(None) => Err(t!("no saved password").to_owned()),
        Err(oauth::OAuthError::Expired(_)) => Err(t!(
            "the sign-in is no longer valid; sign in again on the accounts screen"
        )
        .to_owned()),
        Err(error) => Err(error_chain(&error)),
    }
}

/// What to log in with for an account being edited: the password just
/// typed, or what is saved for the account as it was.
fn password_for(typed: Option<String>, old: Option<&Account>) -> Result<imap::Login, String> {
    if let Some(typed) = typed {
        return Ok(imap::Login::Password(typed));
    }
    if let Some(old) = old.filter(|old| old.auth == AuthKind::OAuth2) {
        return login_of(old);
    }
    // A local account has no server and so no password either.
    let saved = old.filter(|old| !old.is_local()).and_then(|old| {
        credentials::load_password(&old.host, old.port, &old.username)
            .ok()
            .flatten()
    });
    saved
        .map(imap::Login::Password)
        .ok_or_else(|| t!("No password is saved for the account; enter it.").to_owned())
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

/// Whether `account` would be a second account for a mailbox the archive
/// already has. A local account is for no mailbox, so it is never the same.
fn is_same_account(known: &Account, account: &NewAccount) -> bool {
    !known.is_local()
        && known.host.eq_ignore_ascii_case(&account.host)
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
    login: impl Into<imap::Login>,
) -> Result<Vec<ServerFolder>, ImapError> {
    let mut connection = Connection::connect(server, username, login).await?;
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

/// Adds an account whose login was checked: stores its password or its
/// sign-in, adds it to the archive and records its folders, each with the
/// user's decision about archiving it.
pub fn spawn_add_account(
    dir: PathBuf,
    account: NewAccount,
    password: Secret,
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
    password: Secret,
    pin: Option<ContentHash>,
    folders: Vec<(ServerFolder, bool)>,
) -> Result<(), String> {
    let mut archive = open_for_writing(&dir)?;
    let known = archive.accounts().map_err(|error| error_chain(&error))?;
    if known.iter().any(|known| is_same_account(known, &account)) {
        return Err(duplicate());
    }
    match &password {
        Secret::Password(password) => {
            credentials::store_password(&account.host, account.port, &account.username, password)
                .map_err(|error| {
                    t!(
                        "Cannot save the password: {error}",
                        error = error_chain(&error)
                    )
                })?
        }
        Secret::SignIn(refresh) => {
            credentials::store_token(&account.host, account.port, &account.username, refresh)
                .map_err(|error| {
                    t!(
                        "Cannot save the sign-in: {error}",
                        error = error_chain(&error)
                    )
                })?
        }
    }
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

/// What a mailcow server said of itself when it was asked with a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailcowFound {
    pub version: String,
    pub mailboxes: Vec<mailcow::Mailbox>,
    /// The key may write, which adding a mailbox needs.
    pub writes: bool,
    /// The key is the server's own service key, which cannot be changed.
    pub service: bool,
}

/// What went wrong at a mailcow server, in the user's words.
pub fn mailcow_problem(error: &MailcowError) -> String {
    match error {
        MailcowError::NoAddress => t!("Enter the address of the mailcow server.").to_owned(),
        MailcowError::NoKey => t!("Enter the API key.").to_owned(),
        MailcowError::NotSecure => t!(
            "The address must begin with https://, so that the key travels encrypted."
        )
        .to_owned(),
        MailcowError::WrongKey => t!(
            "The server does not accept this API key. Check that it is entered whole and that it is allowed from this computer's address."
        )
        .to_owned(),
        MailcowError::ReadOnly => t!(
            "This API key may only read. Adding a mailbox makes an app password on the server, which needs a key that may also write."
        )
        .to_owned(),
        MailcowError::Unreachable(error) => t!(
            "The server could not be reached. Check the address and the connection. ({error})",
            error = error
        ),
        MailcowError::NotMailcow(error) => t!(
            "That address does not answer as a mailcow server does. ({error})",
            error = error
        ),
        MailcowError::ServiceKey => t!(
            "This is the server's own service key, which cannot be changed."
        )
        .to_owned(),
        other => t!("The server refused: {error}", error = error_chain(other)),
    }
}

/// Asks a mailcow server who it is, what the key may do and which
/// mailboxes it has. Nothing is changed and nothing is kept.
pub fn spawn_mailcow_list(
    address: String,
    key: String,
) -> oneshot::Receiver<Result<(mailcow::Server, MailcowFound), String>> {
    in_background(move || {
        let found = (|| {
            let server = mailcow::Server::new(&address, &key)?;
            let version = server.version()?;
            let rights = server.rights()?;
            let mailboxes = server.mailboxes()?;
            Ok((
                server,
                MailcowFound {
                    version,
                    mailboxes,
                    writes: rights.access == mailcow::Access::ReadWrite,
                    service: rights.service,
                },
            ))
        })()
        .map_err(|error: MailcowError| mailcow_problem(&error));
        if let Err(problem) = &found {
            log::problem("mailcow", problem);
        }
        found
    })
}

/// A mailbox of a mailcow server that was given an app password and
/// logged in to with it. Nothing of it is kept yet. Not `Debug`: it holds
/// the password.
#[derive(Clone)]
pub struct MailcowOpened {
    pub mailbox: mailcow::Mailbox,
    pub password: String,
    /// The folders the mailbox has that can hold mail.
    pub folders: Vec<ServerFolder>,
}

/// What opening or adding mailboxes of a mailcow server has to say.
pub enum MailcowStep {
    /// This mailbox is being worked on.
    Started(String),
    /// The mailbox has its app password and the login with it worked.
    Opened(Box<MailcowOpened>),
    /// The mailbox is an account of the archive.
    Added(String),
    Failed {
        address: String,
        problem: String,
    },
    /// All were gone through.
    Done,
}

/// Gives each of the mailboxes an app password on the server and logs in
/// with it, one after another, and says which folders each has. Before
/// that it takes this program's app password off the mailboxes in
/// `no_longer`, ones opened earlier that the user has unticked since; in
/// one job, so that a mailbox dropped and chosen again is not caught
/// between the two. Nothing is
/// kept: the caller adds them with [`spawn_mailcow_add`] or takes the
/// passwords away again with [`spawn_mailcow_revoke`]. A mailbox that
/// cannot be opened is said so, with no app password left on the server,
/// and the others go on.
pub fn spawn_mailcow_open(
    dir: PathBuf,
    server: mailcow::Server,
    mailboxes: Vec<mailcow::Mailbox>,
    no_longer: Vec<String>,
) -> UnboundedReceiver<MailcowStep> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let name = mailcow::app_name();
        for mailbox in no_longer {
            if let Err(error) = server.revoke(&mailbox, &name) {
                log::problem(
                    "taking an app password off a mailcow server",
                    &mailcow_problem(&error),
                );
            }
        }
        for mailbox in mailboxes {
            let _ = sender.unbounded_send(MailcowStep::Started(mailbox.address.clone()));
            let address = mailbox.address.clone();
            let done = run_mailcow_open(&dir, &server, mailbox);
            if let Err(problem) = &done {
                log::problem("opening a mailbox of a mailcow server", problem);
            }
            let _ = sender.unbounded_send(match done {
                Ok(opened) => MailcowStep::Opened(Box::new(opened)),
                Err(problem) => MailcowStep::Failed { address, problem },
            });
        }
        let _ = sender.unbounded_send(MailcowStep::Done);
    });
    receiver
}

/// The account a mailbox of `server` becomes.
pub fn mailcow_account(server: &mailcow::Server, mailbox: &mailcow::Mailbox) -> NewAccount {
    let (host, port, security) = mailcow::imap_of(server);
    NewAccount {
        name: if mailbox.name.is_empty() {
            mailbox.address.clone()
        } else {
            mailbox.name.clone()
        },
        host,
        port,
        username: mailbox.address.clone(),
        security,
        auth: AuthKind::Password,
    }
}

fn run_mailcow_open(
    dir: &PathBuf,
    server: &mailcow::Server,
    mailbox: mailcow::Mailbox,
) -> Result<MailcowOpened, String> {
    let account = mailcow_account(server, &mailbox);
    {
        // Before anything is made on the server.
        let archive = Archive::open_read_only(dir).map_err(|error| {
            t!(
                "Cannot open the archive: {error}",
                error = error_chain(&error)
            )
        })?;
        let known = archive.accounts().map_err(|error| error_chain(&error))?;
        if known.iter().any(|known| is_same_account(known, &account)) {
            return Err(duplicate());
        }
    }
    let imap = Server {
        host: account.host.clone(),
        port: account.port,
        security: account.security,
        certificates: CertificateCheck::Verify,
    };
    let (password, folders) = runtime()?
        .block_on(mailcow::open_mailbox(server, &mailbox.address, &imap))
        .map_err(|error| match error {
            OpenError::Mailcow(error) => mailcow_problem(&error),
            OpenError::Login(error) => t!(
                "The server made the app password, but the login with it failed, so it was taken away again. {problem}",
                problem = login_problem(&error)
            ),
        })?;
    Ok(MailcowOpened {
        mailbox,
        password,
        folders,
    })
}

/// Adds opened mailboxes of a mailcow server as accounts, one after
/// another: the password to the credential store and the account to the
/// archive, with every folder decided: archived if its place in the
/// mailbox's folders is among the ticked ones, declined if not. A mailbox
/// that cannot be added has its app password taken off the server again.
pub fn spawn_mailcow_add(
    dir: PathBuf,
    server: mailcow::Server,
    mailboxes: Vec<(MailcowOpened, std::collections::BTreeSet<usize>)>,
) -> UnboundedReceiver<MailcowStep> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        for (opened, ticked) in mailboxes {
            let address = opened.mailbox.address.clone();
            let _ = sender.unbounded_send(MailcowStep::Started(address.clone()));
            let account = mailcow_account(&server, &opened.mailbox);
            let folders = opened
                .folders
                .into_iter()
                .enumerate()
                .map(|(index, folder)| (folder, Some(ticked.contains(&index))))
                .collect();
            let done = add_with_folders(
                &dir,
                account,
                &opened.password,
                folders,
                Some(server.host()),
            );
            if done.is_err() {
                // Nothing uses the password now: off the server with it.
                let _ = server.revoke(&address, &mailcow::app_name());
            }
            logged("adding a mailbox of a mailcow server", &done);
            let _ = sender.unbounded_send(match done {
                Ok(()) => MailcowStep::Added(address),
                Err(problem) => MailcowStep::Failed { address, problem },
            });
        }
        let _ = sender.unbounded_send(MailcowStep::Done);
    });
    receiver
}

/// Takes this program's app password off each of the mailboxes again, for
/// mailboxes that were opened and are not going to be added. Says how many
/// could not be asked about.
pub fn spawn_mailcow_revoke(
    server: mailcow::Server,
    mailboxes: Vec<String>,
) -> oneshot::Receiver<usize> {
    in_background(move || {
        let name = mailcow::app_name();
        let mut failed = 0;
        for mailbox in mailboxes {
            if let Err(error) = server.revoke(&mailbox, &name) {
                failed += 1;
                log::problem(
                    "taking an app password off a mailcow server",
                    &mailcow_problem(&error),
                );
            }
        }
        failed
    })
}

/// Adds an account with a password, and its folders, each with a decision
/// about archiving it or with none yet. `mailcow` is the mailcow server
/// that made the password, if one did.
fn add_with_folders(
    dir: &PathBuf,
    account: NewAccount,
    password: &str,
    folders: Vec<(ServerFolder, Option<bool>)>,
    mailcow: Option<&str>,
) -> Result<(), String> {
    let mut archive = open_for_writing(dir)?;
    let known = archive.accounts().map_err(|error| error_chain(&error))?;
    if known.iter().any(|known| is_same_account(known, &account)) {
        return Err(duplicate());
    }
    credentials::store_password(&account.host, account.port, &account.username, password).map_err(
        |error| {
            t!(
                "Cannot save the password: {error}",
                error = error_chain(&error)
            )
        },
    )?;
    let (host, port, username) = (account.host.clone(), account.port, account.username.clone());
    (|| -> Result<(), ArchiveError> {
        let id = archive.add_account(account, imapbro_core::archive::now())?;
        if let Some(server) = mailcow {
            archive.mark_from_mailcow(id, server)?;
        }
        for (folder, archived) in &folders {
            let folder = archive.see_folder(
                id,
                &folder.name,
                folder.delimiter.as_deref(),
                folder.special_use,
            )?;
            if let Some(archived) = archived {
                archive.select_folder(folder, *archived)?;
            }
        }
        Ok(())
    })()
    .map_err(|error| {
        let _ = credentials::delete_password(&host, port, &username);
        t!(
            "The account was not added: {error}",
            error = error_chain(&error)
        )
    })
}

/// Makes the key of a mailcow server read-only, and makes sure it is.
pub fn spawn_mailcow_read_only(server: mailcow::Server) -> oneshot::Receiver<Result<(), String>> {
    in_background(move || {
        let done = server
            .make_read_only()
            .map_err(|error| mailcow_problem(&error));
        logged("making a mailcow key read-only", &done);
        done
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
    // A local account has no server and no password; only its name changes.
    let local = old.is_local();
    let moved =
        !local && (!old.host.eq_ignore_ascii_case(&account.host) || old.port != account.port);
    if !local && old.auth != AuthKind::OAuth2 && (password.is_some() || moved) {
        let imap::Login::Password(password) = password_for(password, Some(old))? else {
            return Err(t!("No password is saved for the account; enter it.").to_owned());
        };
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
        if !local && old.certificate_pin != pin {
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
    if !account.is_local() {
        let _ = credentials::delete_password(&account.host, account.port, &account.username);
        let _ = credentials::delete_token(&account.host, account.port, &account.username);
    }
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
    if account.is_local() {
        return Err(t!("A local account has no server to read folders from.").to_owned());
    }
    let password = login_of(account)?;
    let server = Server::for_account(account);
    let listed = runtime()?
        .block_on(list_folders(&server, &account.username, &password))
        .map_err(|error| login_problem(&error))?;
    let known = archive
        .folders(account.id)
        .map_err(|error| error_chain(&error))?;
    let new = listed
        .iter()
        .filter(|folder| !known.iter().any(|known| known.path == folder.name))
        .count();
    // Also marks the folders the server no longer has.
    sync::record_folders(&mut archive, account.id, &listed).map_err(|error| error_chain(&error))?;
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
        logged("move the archive", &done);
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
        match &done {
            Ok(found) => log::note("check the archive", found),
            Err(problem) => log::problem("check the archive", problem),
        }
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
                "Damaged records: {count}. Run `imapbro verify` for details; the next archiving can bring back messages that are still on the server.",
                count = report.problems.len()
            ))
        }
    }
}

/// Deletes a message from the archive and erases it from the pack files.
pub fn spawn_delete(dir: PathBuf, hashes: Vec<ContentHash>) -> UnboundedReceiver<JobUpdate> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let summary = run_delete(dir, hashes);
        log::note("delete", &summary);
        let _ = sender.unbounded_send(JobUpdate::Finished(summary));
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
    cancel: Arc<AtomicBool>,
) -> UnboundedReceiver<JobUpdate> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let summary = run_restore(dir, request, execute, &cancel, &sender);
        log::note(if execute { "restore" } else { "restore plan" }, &summary);
        let _ = sender.unbounded_send(JobUpdate::Finished(summary));
    });
    receiver
}

fn run_restore(
    dir: PathBuf,
    request: restore::Request,
    execute: bool,
    cancel: &AtomicBool,
    sender: &UnboundedSender<JobUpdate>,
) -> String {
    let send = |update| {
        if let JobUpdate::Problem(problem) = &update {
            log::problem("restore", problem);
        }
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
    // Said here, before anything tries to connect to a server that is not there.
    if let Err(restore::RestoreError::LocalDestination(name)) =
        restore::check_destination(&archive, destination.id)
    {
        return t!(
            "{account} is a local account for imported mail; mail can only be restored to \
             an account on a mail server.",
            account = name
        );
    }
    let password = match login_of(destination) {
        Ok(password) => password,
        Err(problem) => return format!("{}: {problem}", destination.name),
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

        let outcomes = restore::execute_until(
            &mut archive,
            &mut connection,
            &plan,
            &|| cancel.load(std::sync::atomic::Ordering::Relaxed),
            &mut |folder, progress| {
                let row = plan
                    .folders
                    .iter()
                    .position(|planned| std::ptr::eq(planned, folder))
                    .unwrap_or(0);
                send(JobUpdate::Restore {
                    folder: row,
                    restored: progress.restored,
                });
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
        // Stopped only if something was left: a stop may come as the last
        // message goes.
        let left = failed_folders > 0 || restored + (refused as u64) < total;
        let mut text = if left && cancel.load(std::sync::atomic::Ordering::Relaxed) {
            t!(
                "The restore was stopped. Messages restored: {restored}. To go on, prepare the plan again: what is at the destination already is skipped.",
                restored = restored
            )
        } else {
            t!("Messages restored: {restored}", restored = restored)
        };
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

/// How far an import or an export has got, or how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferStep {
    /// `indexing` is set while an import indexes what it has read. Before
    /// that an import counts files, or bytes of an mbox file; an export
    /// counts messages.
    Progress {
        done: u64,
        total: u64,
        indexing: bool,
    },
    Done(Result<TransferSummary, String>),
}

/// How an import or an export ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TransferSummary {
    /// The counts, in a sentence.
    pub text: String,
    /// The first few files or messages that were left out, and why.
    pub problems: Vec<String>,
    /// The local account an import went into.
    pub account: Option<i64>,
}

/// Failures a summary names; the rest are only counted.
const PROBLEMS_SHOWN: usize = 5;

/// The local account called `name`, whatever the case of its letters: its
/// id, or `None` if it has yet to be made. A name that an account with a
/// server already has cannot be used.
fn local_account(accounts: &[Account], name: &str) -> Result<Option<i64>, String> {
    let wanted = name.to_lowercase();
    match accounts
        .iter()
        .find(|account| account.name.to_lowercase() == wanted)
    {
        Some(account) if account.is_local() => Ok(Some(account.id)),
        Some(account) => Err(t!(
            "{account} is an account on a mail server; choose another name for the account \
             to import into.",
            account = account.name
        )),
        None => Ok(None),
    }
}

fn import_summary(report: &ImportReport, account: i64) -> TransferSummary {
    let mut text = t!(
        "Imported: {imported}; already in the archive: {already}; could not be read: {failed}.",
        imported = report.imported,
        already = report.already_there,
        failed = report.failed_count
    );
    if report.skipped_deleted > 0 {
        text.push(' ');
        text.push_str(&t!(
            "Left out because they were deleted from the archive earlier: {count}.",
            count = report.skipped_deleted
        ));
    }
    TransferSummary {
        text,
        problems: report
            .failed
            .iter()
            .take(PROBLEMS_SHOWN)
            .map(|(path, reason)| format!("{}: {reason}", path.display()))
            .collect(),
        account: Some(account),
    }
}

fn export_summary(report: &ExportReport) -> TransferSummary {
    let mut text = t!(
        "Exported: {exported}; files written: {files}.",
        exported = report.exported,
        files = report.files
    );
    if report.failed_count > 0 {
        text.push(' ');
        text.push_str(&t!(
            "Could not be read from the archive: {failed}.",
            failed = report.failed_count
        ));
    }
    TransferSummary {
        text,
        problems: report
            .failed
            .iter()
            .take(PROBLEMS_SHOWN)
            .map(|(hash, reason)| format!("{hash}: {reason}"))
            .collect(),
        account: None,
    }
}

/// Imports mail files into the local account called `account`, which is made
/// if the archive has none by that name. A directory is read as a tree of
/// `.eml` files; a file as an mbox, into `folder` or a folder named after the
/// file.
pub fn spawn_import(
    dir: PathBuf,
    path: PathBuf,
    account: String,
    folder: Option<String>,
) -> UnboundedReceiver<TransferStep> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let done = run_import(&dir, &path, &account, folder, &sender);
        logged("import", &done);
        let _ = sender.unbounded_send(TransferStep::Done(done));
    });
    receiver
}

fn run_import(
    dir: &PathBuf,
    path: &PathBuf,
    account: &str,
    folder: Option<String>,
    sender: &UnboundedSender<TransferStep>,
) -> Result<TransferSummary, String> {
    let about = std::fs::metadata(path).map_err(|error| {
        t!(
            "Cannot read {path}: {error}",
            path = path.display(),
            error = error
        )
    })?;
    let mut archive = open_for_writing(dir)?;
    let accounts = archive.accounts().map_err(|error| error_chain(&error))?;
    let account = match local_account(&accounts, account)? {
        Some(id) => id,
        None => archive
            .add_local_account(account, imapbro_core::archive::now())
            .map_err(|error| {
                t!(
                    "The account was not added: {error}",
                    error = error_chain(&error)
                )
            })?,
    };
    let mut progress = |progress: ImportProgress| {
        let _ = sender.unbounded_send(TransferStep::Progress {
            done: progress.done,
            total: progress.total,
            indexing: progress.stage == ImportStage::Indexing,
        });
    };
    let report = if about.is_dir() {
        transfer::import_eml_dir(&mut archive, account, path, &mut progress)
    } else {
        let folder = folder
            .or_else(|| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .ok_or_else(|| t!("Enter a name for the folder.").to_owned())?;
        transfer::import_mbox(&mut archive, account, path, &folder, &mut progress)
    };
    let report =
        report.map_err(|error| t!("The import stopped: {error}", error = error_chain(&error)))?;
    Ok(import_summary(&report, account))
}

/// Writes the messages of `scope` to `destination`, as `.eml` files or as
/// mbox files. The archive is only read.
pub fn spawn_export(
    dir: PathBuf,
    scope: ExportScope,
    destination: PathBuf,
    mbox: bool,
) -> UnboundedReceiver<TransferStep> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        let done = run_export(&dir, &scope, &destination, mbox, &sender);
        logged("export", &done);
        let _ = sender.unbounded_send(TransferStep::Done(done));
    });
    receiver
}

fn run_export(
    dir: &PathBuf,
    scope: &ExportScope,
    destination: &std::path::Path,
    mbox: bool,
    sender: &UnboundedSender<TransferStep>,
) -> Result<TransferSummary, String> {
    let archive = Archive::open_read_only(dir).map_err(|error| {
        t!(
            "Cannot open the archive: {error}",
            error = error_chain(&error)
        )
    })?;
    let mut progress = |progress: ExportProgress| {
        let _ = sender.unbounded_send(TransferStep::Progress {
            done: progress.done,
            total: progress.total,
            indexing: false,
        });
    };
    let report = if mbox {
        transfer::export_mbox(&archive, scope, destination, &mut progress)
    } else {
        transfer::export_eml(&archive, scope, destination, &mut progress)
    };
    let report =
        report.map_err(|error| t!("The export stopped: {error}", error = error_chain(&error)))?;
    Ok(export_summary(&report))
}

/// A mailbox mail is exported to. It need not be an account of the archive.
#[derive(Debug, Clone)]
pub struct Mailbox {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub username: String,
    /// The password that was typed; `None` uses the one saved for the
    /// mailbox.
    pub password: Option<String>,
    /// The certificate the user chose to trust for this server.
    pub pin: Option<ContentHash>,
    /// The folder to export below, if any.
    pub into: Option<String>,
}

/// One destination folder of a plan for an export to a mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxRow {
    /// Empty for hand-picked messages.
    pub source: String,
    pub destination: String,
    pub new_folder: bool,
    pub to_send: u64,
    pub bytes: u64,
    pub already_there: u64,
}

/// What an export to a mailbox has to say while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailboxStep {
    Status(String),
    /// The server's certificate cannot be verified; this is its fingerprint.
    /// The job ends here; trying again with the fingerprint trusts it.
    Untrusted(ContentHash),
    /// The login worked and this is what would be sent.
    Plan(Vec<MailboxRow>),
    Progress {
        done: u64,
        total: u64,
    },
    Done(Result<TransferSummary, String>),
}

/// Plans an export of `scope` to `mailbox` and, if `execute` is set, carries
/// it out. The archive is only read. Setting `cancel` stops the sending
/// after the message that is on its way.
pub fn spawn_export_mailbox(
    dir: PathBuf,
    scope: ExportScope,
    mailbox: Mailbox,
    execute: bool,
    cancel: Arc<AtomicBool>,
) -> UnboundedReceiver<MailboxStep> {
    let (sender, receiver) = unbounded();
    std::thread::spawn(move || {
        if let Some(done) = run_export_mailbox(&dir, scope, &mailbox, execute, &cancel, &sender) {
            logged("export to a mailbox", &done);
            let _ = sender.unbounded_send(MailboxStep::Done(done));
        }
    });
    receiver
}

/// `None` when the job ended by asking about the server's certificate.
fn run_export_mailbox(
    dir: &PathBuf,
    scope: ExportScope,
    mailbox: &Mailbox,
    execute: bool,
    cancel: &AtomicBool,
    sender: &UnboundedSender<MailboxStep>,
) -> Option<Result<TransferSummary, String>> {
    let send = |step| {
        let _ = sender.unbounded_send(step);
    };
    let archive = match Archive::open_read_only(dir) {
        Ok(archive) => archive,
        Err(error) => {
            return Some(Err(t!(
                "Cannot open the archive: {error}",
                error = error_chain(&error)
            )));
        }
    };
    let password = match &mailbox.password {
        Some(password) => password.clone(),
        None => match credentials::load_password(&mailbox.host, mailbox.port, &mailbox.username) {
            Ok(Some(password)) => password,
            Ok(None) => {
                return Some(Err(
                    t!("No password is saved for this mailbox; enter it.").to_owned()
                ));
            }
            Err(error) => return Some(Err(error_chain(&error))),
        },
    };
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(problem) => return Some(Err(problem)),
    };
    let server = Server {
        host: mailbox.host.clone(),
        port: mailbox.port,
        security: mailbox.security,
        certificates: match mailbox.pin {
            Some(pin) => CertificateCheck::Pinned(pin),
            None => CertificateCheck::Verify,
        },
    };

    runtime.block_on(async {
        send(MailboxStep::Status(t!(
            "{account}: connecting…",
            account = mailbox.username
        )));
        let mut connection = match Connection::connect(&server, &mailbox.username, &password).await
        {
            Ok(connection) => connection,
            // Most likely a certificate the system does not trust. Read it,
            // and let the user decide about it.
            Err(ImapError::Tls(_))
                if mailbox.pin.is_none() && mailbox.security != Security::Plain =>
            {
                return match imap::probe_certificate(&server).await {
                    Ok(fingerprint) => {
                        send(MailboxStep::Untrusted(fingerprint));
                        None
                    }
                    Err(_) => Some(Err(t!(
                        "Cannot establish a secure connection to the server."
                    )
                    .to_owned())),
                };
            }
            Err(error) => return Some(Err(login_problem(&error))),
        };
        send(MailboxStep::Status(
            t!("Comparing the archive with the mailbox…").to_owned(),
        ));
        let request = restore::ExportRequest {
            scope,
            into: mailbox.into.clone(),
        };
        let plan = match restore::plan_export(&archive, &mut connection, &request).await {
            Ok(plan) => plan,
            Err(error) => {
                return Some(Err(t!(
                    "Cannot work out the plan: {error}",
                    error = error_chain(&error)
                )));
            }
        };
        let rows: Vec<MailboxRow> = plan
            .folders
            .iter()
            .map(|folder| MailboxRow {
                source: folder.source.clone(),
                destination: imap::display_name(&folder.destination),
                new_folder: !folder.destination_exists,
                to_send: folder.messages.len() as u64,
                bytes: folder.bytes(),
                already_there: folder.already_there,
            })
            .collect();
        let total: u64 = rows.iter().map(|row| row.to_send).sum();
        send(MailboxStep::Plan(rows));
        if !execute {
            let _ = connection.logout().await;
            return Some(Ok(TransferSummary {
                text: t!(
                    "The plan is ready: {total} messages to export.",
                    total = total
                ),
                ..TransferSummary::default()
            }));
        }

        // Folders are sent one after another; what the earlier ones sent is
        // added to how far the current one has got.
        let mut before = 0;
        let mut current = (0, 0);
        let outcomes = restore::execute_export(
            &archive,
            &mut connection,
            &plan,
            &mut |folder, progress| {
                if folder != current.0 {
                    before += current.1;
                    current = (folder, 0);
                }
                current.1 = progress.restored;
                send(MailboxStep::Progress {
                    done: before + progress.restored,
                    total,
                });
            },
            &|| cancel.load(std::sync::atomic::Ordering::Relaxed),
        )
        .await;
        let _ = connection.logout().await;

        let (mut sent, mut bytes) = (0, 0);
        let mut problems = Vec::new();
        for outcome in outcomes {
            let name = imap::display_name(&plan.folders[outcome.folder].destination);
            match outcome.result {
                Ok(report) => {
                    sent += report.restored;
                    bytes += report.restored_bytes;
                    for failure in report.failed.iter().take(5) {
                        problems.push(t!(
                            "{folder}: the server refused a message: {reason}",
                            folder = name,
                            reason = failure.reason
                        ));
                    }
                }
                Err(error) => problems.push(format!("{name}: {}", error_chain(&error))),
            }
        }
        problems.truncate(10);
        let stopped = cancel.load(std::sync::atomic::Ordering::Relaxed);
        Some(Ok(TransferSummary {
            text: if stopped {
                t!(
                    "Stopped. Exported to the mailbox: {sent} of {total} messages ({size}); \
                     the rest can be exported another time.",
                    sent = sent,
                    total = total,
                    size = crate::readable_size(bytes)
                )
            } else {
                t!(
                    "Exported to the mailbox: {sent} of {total} messages ({size}).",
                    sent = sent,
                    total = total,
                    size = crate::readable_size(bytes)
                )
            },
            problems,
            account: None,
        }))
    })
}

/// Keeps the password of a mailbox mail is exported to, in the system's
/// credential store, where an account for the same mailbox would look too.
pub fn remember_mailbox_password(mailbox: &Mailbox) -> Result<(), String> {
    match &mailbox.password {
        Some(password) => {
            credentials::store_password(&mailbox.host, mailbox.port, &mailbox.username, password)
                .map_err(|error| error_chain(&error))
        }
        None => Ok(()),
    }
}

/// Forgets the password of a mailbox that is no longer a saved destination,
/// unless the archive in `dir` has an account for that mailbox, whose
/// password it then is as well.
pub fn forget_mailbox_password(dir: &PathBuf, host: &str, port: u16, username: &str) {
    let accounts = Archive::open_read_only(dir)
        .and_then(|archive| archive.accounts())
        .unwrap_or_default();
    let in_use = accounts.iter().any(|account| {
        !account.is_local()
            && account.host.eq_ignore_ascii_case(host)
            && account.port == port
            && account.username == username
    });
    if !in_use {
        let _ = credentials::delete_password(host, port, username);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use imapbro_core::archive::{Account, AuthKind, NewAccount, Security};
    use imapbro_core::transfer::{ExportReport, ImportReport};

    use super::{export_summary, import_summary, is_same_account, local_account};

    fn account(id: i64, name: &str, auth: AuthKind) -> Account {
        let local = auth == AuthKind::Local;
        Account {
            id,
            name: name.to_owned(),
            host: if local { "" } else { "mail.example.com" }.to_owned(),
            port: if local { 0 } else { 993 },
            username: if local { "" } else { "ana@example.com" }.to_owned(),
            security: Security::Tls,
            auth,
            created_at: 0,
            certificate_pin: None,
            mailcow: None,
        }
    }

    #[test]
    fn mail_is_imported_into_a_local_account_only() {
        let accounts = [
            account(1, "Ured", AuthKind::Password),
            account(2, "Uvezeno Šćž", AuthKind::Local),
        ];
        assert_eq!(local_account(&accounts, "uvezeno šćž"), Ok(Some(2)));
        assert_eq!(local_account(&accounts, "Stara pošta"), Ok(None));
        assert!(local_account(&accounts, "URED").is_err());
    }

    #[test]
    fn a_local_account_is_never_the_same_as_a_new_one() {
        let new = |host: &str, port, username: &str| NewAccount {
            name: "Novi".to_owned(),
            host: host.to_owned(),
            port,
            username: username.to_owned(),
            security: Security::Tls,
            auth: AuthKind::Password,
        };
        let known = account(1, "Ured", AuthKind::Password);
        assert!(is_same_account(
            &known,
            &new("MAIL.example.com", 993, "ana@example.com")
        ));
        assert!(!is_same_account(
            &known,
            &new("mail.example.com", 143, "ana@example.com")
        ));
        let local = account(2, "Uvezeno", AuthKind::Local);
        assert!(!is_same_account(&local, &new("", 0, "")));
    }

    #[test]
    fn a_summary_counts_everything_and_names_the_first_failures() {
        let mut report = ImportReport {
            imported: 7,
            already_there: 2,
            folders: 3,
            ..ImportReport::default()
        };
        let summary = import_summary(&report, 4);
        assert_eq!(
            summary.text,
            "Imported: 7; already in the archive: 2; could not be read: 0."
        );
        assert!(summary.problems.is_empty());
        assert_eq!(summary.account, Some(4));

        report.skipped_deleted = 1;
        report.failed_count = 9;
        report.failed = (0..9)
            .map(|number| (PathBuf::from(format!("{number}.eml")), "empty".to_owned()))
            .collect();
        let summary = import_summary(&report, 4);
        assert_eq!(
            summary.text,
            "Imported: 7; already in the archive: 2; could not be read: 9. \
             Left out because they were deleted from the archive earlier: 1."
        );
        assert_eq!(summary.problems.len(), 5);
        assert_eq!(summary.problems[0], "0.eml: empty");

        let exported = ExportReport {
            exported: 12,
            files: 3,
            failed: vec![("abc".to_owned(), "damaged".to_owned())],
            failed_count: 1,
        };
        let summary = export_summary(&exported);
        assert_eq!(
            summary.text,
            "Exported: 12; files written: 3. Could not be read from the archive: 1."
        );
        assert_eq!(summary.problems, ["abc: damaged"]);
    }
}
