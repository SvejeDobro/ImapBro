//! Bringing the archive up to date with the server.
//!
//! For each selected folder the server's full list of UIDs and flags is
//! compared with what the archive holds. That one cheap listing yields
//! everything a sync has to do: messages the archive lacks are fetched, flags
//! that differ are updated, and messages that are gone from the server are
//! marked as gone (and kept). Messages are committed in batches, so an
//! interrupted sync continues where it stopped.

use crate::Archive;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::archive::{Account, ArchiveError, Batch, Event, Folder, SyncRun, now};
use crate::imap::{Connection, ImapError, Login, RemoteMessage, Server, ServerFolder};
use crate::search::IndexProgress;

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(transparent)]
    Imap(#[from] ImapError),
    #[error(transparent)]
    Archive(#[from] ArchiveError),
}

#[derive(Debug, Clone)]
pub struct SyncOptions {
    /// Most messages fetched and committed in one go.
    pub batch_messages: usize,
    /// Most message bytes fetched in one go. A single larger message is still
    /// fetched, on its own.
    pub batch_bytes: u64,
    /// Set this to true to stop the sync. It stops between batches, so
    /// everything fetched so far is kept and the next sync carries on from
    /// there.
    pub cancel: Arc<AtomicBool>,
    /// Accounts that are not synced because the edition has no place for
    /// them (`license::Places`). They are told of and otherwise left alone.
    pub passed_over: Vec<i64>,
}

impl SyncOptions {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            batch_messages: 100,
            batch_bytes: 32 * 1024 * 1024,
            cancel: Arc::default(),
            passed_over: Vec::new(),
        }
    }
}

/// What a sync did to one folder.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FolderReport {
    /// Messages downloaded and recorded in this folder.
    pub fetched: u64,
    pub fetched_bytes: u64,
    /// Archived messages whose flags changed on the server.
    pub flags_changed: u64,
    /// Archived messages that are no longer in the folder on the server.
    pub gone: u64,
    /// The server gave the folder a new UIDVALIDITY, so it was scanned afresh.
    pub uidvalidity_changed: bool,
    /// Messages that disappeared between being listed and being fetched.
    pub vanished: u64,
    /// The sync was told to stop before the folder was finished.
    pub cancelled: bool,
    /// The folder is no longer on the server; `gone` counts what was in it.
    pub left_server: bool,
    /// Messages the folder holds on the server.
    pub on_server: u64,
}

/// How far the download of a folder has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub fetched: u64,
    pub to_fetch: u64,
    /// Messages the folder holds on the server, those already archived
    /// with the rest.
    pub in_folder: u64,
}

/// The result of syncing one folder of an account.
#[derive(Debug)]
pub struct FolderOutcome {
    pub folder: Folder,
    pub result: Result<FolderReport, SyncError>,
}

/// What a sync of the whole archive is doing, as it happens.
#[derive(Debug)]
pub enum Update<'a> {
    AccountStarted(&'a Account),
    /// The account could not be reached or logged in to; its folders are
    /// skipped.
    AccountFailed {
        account: &'a Account,
        error: String,
    },
    /// Every folder of the account has had its turn.
    AccountFinished(&'a Account),
    /// The account has no folder marked for archiving.
    NothingSelected(&'a Account),
    /// The account was not synced: the edition has no place for it.
    AccountPassedOver(&'a Account),
    FolderProgress {
        folder: &'a Folder,
        progress: Progress,
    },
    FolderFinished {
        folder: &'a Folder,
        report: FolderReport,
    },
    FolderFailed {
        folder: &'a Folder,
        error: String,
    },
    Indexing(IndexProgress),
}

/// Totals of a sync of the whole archive.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub fetched: u64,
    pub fetched_bytes: u64,
    pub flags_changed: u64,
    pub gone: u64,
    /// Accounts and folders that could not be synced.
    pub failures: u64,
    pub indexed: u64,
    /// Folders on the server that nobody has decided about yet. They are not
    /// archived until the user approves them.
    pub undecided_folders: u64,
    /// The sync was told to stop and did, before it was through.
    pub cancelled: bool,
    /// Accounts that were not synced because the edition has no place for
    /// them.
    pub passed_over: u64,
}

/// Writes a finished sync of an account to the archive's log.
fn log_run(archive: &mut Archive, mut run: SyncRun) -> Result<(), SyncError> {
    run.finished_at = now();
    Ok(archive.record_sync(&run)?)
}

/// Syncs every account of the archive (or only one), then indexes what was
/// fetched. `login` supplies what each account logs in with, or says why there is
/// none. Failures of single accounts and folders are reported through `update`
/// and counted; only a failure of the archive itself is returned as an error.
pub async fn sync_archive(
    archive: &mut Archive,
    only: Option<i64>,
    login: &dyn Fn(&Account) -> Result<Login, String>,
    options: &SyncOptions,
    update: &mut dyn FnMut(Update<'_>),
) -> Result<Summary, SyncError> {
    let mut summary = Summary::default();
    for account in archive.accounts()? {
        if only.is_some_and(|id| id != account.id) {
            continue;
        }
        // Imported mail has no server to compare with. That is not a failed
        // sync, nor one worth a line in the log: there is nothing to say.
        if account.is_local() {
            continue;
        }
        // Nor is an account the edition has no place for: it is said once
        // and the log keeps to what was tried.
        if options.passed_over.contains(&account.id) {
            summary.passed_over += 1;
            update(Update::AccountPassedOver(&account));
            continue;
        }
        if options.cancelled() {
            summary.cancelled = true;
            break;
        }
        update(Update::AccountStarted(&account));
        let mut run = SyncRun {
            account_id: account.id,
            started_at: now(),
            ..SyncRun::default()
        };
        let connected = match login(&account) {
            Ok(login) => {
                Connection::connect(&Server::for_account(&account), &account.username, &login)
                    .await
                    .map_err(|error| crate::error_chain(&error))
            }
            Err(reason) => Err(reason),
        };
        let mut connection = match connected {
            Ok(connection) => connection,
            Err(error) => {
                summary.failures += 1;
                run.error = Some(error.clone());
                update(Update::AccountFailed {
                    account: &account,
                    error,
                });
                log_run(archive, run)?;
                continue;
            }
        };

        let outcomes = sync_account(
            archive,
            &mut connection,
            account.id,
            options,
            &mut |folder, progress| update(Update::FolderProgress { folder, progress }),
        )
        .await;
        match outcomes {
            Err(SyncError::Archive(error)) => return Err(SyncError::Archive(error)),
            Err(error) => {
                summary.failures += 1;
                let error = crate::error_chain(&error);
                run.error = Some(error.clone());
                update(Update::AccountFailed {
                    account: &account,
                    error,
                });
            }
            Ok(outcomes) => {
                if outcomes.is_empty() {
                    update(Update::NothingSelected(&account));
                }
                for outcome in outcomes {
                    match outcome.result {
                        Ok(report) => {
                            run.cancelled |= report.cancelled;
                            run.fetched += report.fetched;
                            run.flags_changed += report.flags_changed;
                            run.gone += report.gone;
                            summary.cancelled |= report.cancelled;
                            summary.fetched += report.fetched;
                            summary.fetched_bytes += report.fetched_bytes;
                            summary.flags_changed += report.flags_changed;
                            summary.gone += report.gone;
                            update(Update::FolderFinished {
                                folder: &outcome.folder,
                                report,
                            });
                        }
                        Err(SyncError::Archive(error)) => return Err(SyncError::Archive(error)),
                        Err(error) => {
                            summary.failures += 1;
                            run.failed_folders += 1;
                            update(Update::FolderFailed {
                                folder: &outcome.folder,
                                error: crate::error_chain(&error),
                            });
                        }
                    }
                }
            }
        }
        let _ = connection.logout().await;
        log_run(archive, run)?;
        update(Update::AccountFinished(&account));
    }

    let indexed = archive.index_pending(&mut |progress| update(Update::Indexing(progress)))?;
    summary.indexed = indexed.indexed;
    for account in archive.accounts()? {
        if only.is_none_or(|id| id == account.id) {
            let folders = archive.folders(account.id)?;
            summary.undecided_folders += folders
                .iter()
                .filter(|folder| !folder.decided && folder.gone_at.is_none())
                .count() as u64;
        }
    }
    Ok(summary)
}

/// Brings the archive's list of an account's folders in step with what the
/// server lists: folders it did not know are recorded (and stay undecided),
/// and folders the server no longer has are marked as gone from it, with
/// the mail that was in them. Returns the folders that have just left, each
/// with the number of messages that left with it.
///
/// A folder renamed on the server is, to IMAP, one that left and another
/// that appeared.
pub fn record_folders(
    archive: &mut Archive,
    account_id: i64,
    listed: &[ServerFolder],
) -> Result<Vec<(Folder, u64)>, ArchiveError> {
    for folder in listed.iter().filter(|folder| folder.selectable) {
        archive.see_folder(
            account_id,
            &folder.name,
            folder.delimiter.as_deref(),
            folder.special_use,
        )?;
    }
    let at = now();
    let mut left = Vec::new();
    for mut folder in archive.folders(account_id)? {
        let there = listed
            .iter()
            .any(|listed| listed.selectable && listed.name == folder.path);
        if !there && folder.gone_at.is_none() {
            let messages = archive.folder_left_server(folder.id, at)?;
            folder.gone_at = Some(at);
            left.push((folder, messages));
        }
    }
    Ok(left)
}

/// Syncs every selected folder of an account.
///
/// The folder list is refreshed from the server first. A folder that is no
/// longer there is not a failure: it is marked as gone from the server and
/// reported once, when that is found. A folder that fails does not stop the
/// others; its error is in its outcome.
pub async fn sync_account(
    archive: &mut Archive,
    connection: &mut Connection,
    account_id: i64,
    options: &SyncOptions,
    progress: &mut dyn FnMut(&Folder, Progress),
) -> Result<Vec<FolderOutcome>, SyncError> {
    let listed = connection.list_folders().await?;
    let mut outcomes = Vec::new();
    for (folder, messages) in record_folders(archive, account_id, &listed)? {
        if folder.selected {
            let report = FolderReport {
                gone: messages,
                left_server: true,
                ..FolderReport::default()
            };
            outcomes.push(FolderOutcome {
                folder,
                result: Ok(report),
            });
        }
    }
    for folder in archive.folders(account_id)? {
        if !folder.selected || folder.gone_at.is_some() {
            continue;
        }
        if options.cancelled() {
            break;
        }
        let result = sync_folder(archive, connection, &folder, options, &mut |update| {
            progress(&folder, update)
        })
        .await;
        // The archive itself failing (a full disk, say) is no folder's
        // fault, and the next folder would meet the same: the sync ends.
        let archive_failed = matches!(result, Err(SyncError::Archive(_)));
        outcomes.push(FolderOutcome { folder, result });
        if archive_failed {
            break;
        }
    }
    Ok(outcomes)
}

/// Syncs one folder.
pub async fn sync_folder(
    archive: &mut Archive,
    connection: &mut Connection,
    folder: &Folder,
    options: &SyncOptions,
    progress: &mut dyn FnMut(Progress),
) -> Result<FolderReport, SyncError> {
    let mut report = FolderReport::default();

    let mailbox = connection.examine(&folder.path).await?;
    let uidvalidity = mailbox.uid_validity;
    if folder.uidvalidity != Some(uidvalidity) {
        report.uidvalidity_changed = folder.uidvalidity.is_some();
        let mut batch = Batch::new();
        batch.push(Event::UidValiditySet {
            folder_id: folder.id,
            uidvalidity,
            at: now(),
        });
        archive.commit(batch)?;
    }

    let remote = if mailbox.exists == 0 {
        Vec::new()
    } else {
        connection.list_messages().await?
    };
    let in_folder = remote.len() as u64;
    report.on_server = in_folder;
    let mut archived = archive.live_locations(folder.id, uidvalidity)?;

    // Compare: what is new, what changed, what is gone.
    let mut changes = Batch::new();
    let mut missing: Vec<&RemoteMessage> = Vec::new();
    for message in &remote {
        match archived.remove(&message.uid) {
            Some(mut flags) => {
                flags.sort();
                if flags != message.flags {
                    report.flags_changed += 1;
                    changes.push(Event::FlagsChanged {
                        folder_id: folder.id,
                        uidvalidity,
                        uid: message.uid,
                        flags: message.flags.clone(),
                    });
                }
            }
            None => missing.push(message),
        }
    }
    let mut gone: Vec<u32> = archived.into_keys().collect();
    gone.sort_unstable();
    let at = now();
    for uid in gone {
        report.gone += 1;
        changes.push(Event::LocationGone {
            folder_id: folder.id,
            uidvalidity,
            uid,
            at,
        });
    }
    if !changes.is_empty() {
        archive.commit(changes)?;
    }

    // Fetch what the archive lacks, a batch at a time.
    let to_fetch = missing.len() as u64;
    if to_fetch > 0 {
        // Say how much there is before the first batch arrives.
        progress(Progress {
            fetched: 0,
            to_fetch,
            in_folder,
        });
    }
    let mut start = 0;
    while start < missing.len() {
        if options.cancelled() {
            report.cancelled = true;
            break;
        }
        let mut end = start;
        let mut bytes = 0u64;
        while end < missing.len() && end - start < options.batch_messages.max(1) {
            let size = u64::from(missing[end].size);
            if end > start && bytes + size > options.batch_bytes {
                break;
            }
            bytes += size;
            end += 1;
        }
        let uids: Vec<u32> = missing[start..end]
            .iter()
            .map(|message| message.uid)
            .collect();
        let fetched = connection.fetch_messages(&uids).await?;
        report.vanished += uids.len().saturating_sub(fetched.len()) as u64;

        let at = now();
        let mut batch = Batch::new();
        for message in fetched {
            report.fetched += 1;
            report.fetched_bytes += message.raw.len() as u64;
            let hash = batch.add_message(message.raw);
            batch.push(Event::LocationSeen {
                folder_id: folder.id,
                uidvalidity,
                uid: message.uid,
                hash,
                flags: message.flags,
                internal_date: message.internal_date,
                at,
            });
        }
        archive.commit(batch)?;

        start = end;
        progress(Progress {
            fetched: start as u64,
            to_fetch,
            in_folder,
        });
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_local_account_is_passed_over_without_a_word() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Archive::create(dir.path().join("arhiva")).unwrap();
        let local = archive.add_local_account("Uvezeno", 100).unwrap();

        for only in [None, Some(local)] {
            let mut updates = Vec::new();
            let summary = sync_archive(
                &mut archive,
                only,
                &|_| panic!("a local account has no password to ask for"),
                &SyncOptions::default(),
                &mut |update| updates.push(format!("{update:?}")),
            )
            .await
            .unwrap();
            assert_eq!(summary, Summary::default());
            assert_eq!(updates, Vec::<String>::new());
        }
        assert!(archive.sync_runs(10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn nothing_connects_to_the_server_a_local_account_does_not_have() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Archive::create(dir.path().join("arhiva")).unwrap();
        archive.add_local_account("Uvezeno", 100).unwrap();
        let account = &archive.accounts().unwrap()[0];

        let server = Server::for_account(account);
        assert!(matches!(
            Connection::connect(&server, &account.username, "tajna").await,
            Err(ImapError::NoServer)
        ));
        assert!(matches!(
            crate::imap::probe_certificate(&server).await,
            Err(ImapError::NoServer)
        ));
    }
}

/// Tests against the Dovecot container from `dev/docker-compose.yml`.
/// Run with `cargo test -- --ignored` while it is up.
#[cfg(test)]
mod dovecot_tests {
    use futures_util::TryStreamExt;
    use tempfile::TempDir;

    use super::*;
    use crate::ContentHash;
    use crate::archive::{AuthKind, NewAccount, Security};
    use crate::imap::test_server::{PASSWORD, TLS_PORT, fresh_user, tls};

    const RECEIVED: i64 = 1_700_000_000;

    /// A message with CRLF line endings and bytes that are not valid UTF-8.
    fn message(subject: &str) -> Vec<u8> {
        let mut raw = format!(
            "From: Ivan <ivan@example.com>\r\nTo: ana@example.com\r\nSubject: {subject}\r\n\
             MIME-Version: 1.0\r\nContent-Type: text/plain; charset=windows-1250\r\n\
             Content-Transfer-Encoding: 8bit\r\n\r\n"
        )
        .into_bytes();
        raw.extend_from_slice(
            b"Po\x9atovani,\r\nra\xe8un je u privitku. \x8ea\xb3osno, ali istinito.\r\n",
        );
        raw
    }

    struct Fixture {
        _dir: TempDir,
        archive: Archive,
        connection: Connection,
        account: i64,
    }

    impl Fixture {
        async fn new(test: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let user = fresh_user(test);
            let mut archive = Archive::create(dir.path().join("arhiva")).unwrap();
            let account = archive
                .add_account(
                    NewAccount {
                        name: test.to_owned(),
                        host: "127.0.0.1".to_owned(),
                        port: TLS_PORT,
                        username: user.clone(),
                        security: Security::Tls,
                        auth: AuthKind::Password,
                    },
                    now(),
                )
                .unwrap();
            let connection = Connection::connect(&tls(), &user, PASSWORD).await.unwrap();
            Self {
                _dir: dir,
                archive,
                connection,
                account,
            }
        }

        async fn append(&mut self, folder: &str, flags: &[&str], raw: &[u8]) {
            let flags: Vec<String> = flags.iter().map(|flag| flag.to_string()).collect();
            self.connection
                .append(folder, &flags, Some(RECEIVED), raw)
                .await
                .unwrap();
        }

        /// Refreshes the folder list and marks the named folders for archiving.
        async fn select(&mut self, names: &[&str]) {
            for listed in self.connection.list_folders().await.unwrap() {
                let id = self
                    .archive
                    .see_folder(
                        self.account,
                        &listed.name,
                        listed.delimiter.as_deref(),
                        listed.special_use,
                    )
                    .unwrap();
                if names.contains(&listed.name.as_str()) {
                    self.archive.select_folder(id, true).unwrap();
                }
            }
        }

        fn folder(&self, name: &str) -> Folder {
            self.archive
                .folders(self.account)
                .unwrap()
                .into_iter()
                .find(|folder| folder.path == name)
                .unwrap()
        }

        async fn sync(&mut self, name: &str) -> FolderReport {
            self.sync_with(name, &SyncOptions::default()).await
        }

        async fn sync_with(&mut self, name: &str, options: &SyncOptions) -> FolderReport {
            let folder = self.folder(name);
            sync_folder(
                &mut self.archive,
                &mut self.connection,
                &folder,
                options,
                &mut |_| {},
            )
            .await
            .unwrap()
        }

        /// Runs a flag change on the server, by UID, in a writable session.
        async fn store(&mut self, folder: &str, uid: u32, change: &str) {
            let session = &mut self.connection.session;
            session.select(folder).await.unwrap();
            let _: Vec<_> = session
                .uid_store(uid.to_string(), change)
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
        }

        async fn expunge(&mut self) {
            let _: Vec<_> = self
                .connection
                .session
                .expunge()
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn the_first_sync_archives_everything_and_later_ones_only_what_is_new() {
        let mut fixture = Fixture::new("sync-first").await;
        let (one, two, three) = (message("prva"), message("druga"), message("treća"));
        fixture.append("INBOX", &["\\Seen"], &one).await;
        fixture.append("INBOX", &[], &two).await;
        fixture
            .append("INBOX", &["\\Flagged", "\\Seen"], &three)
            .await;
        fixture.select(&["INBOX"]).await;

        let first = fixture.sync("INBOX").await;
        assert_eq!(first.fetched, 3);
        assert_eq!(
            first.fetched_bytes,
            (one.len() + two.len() + three.len()) as u64
        );
        assert!(!first.uidvalidity_changed);

        // Byte for byte what was put on the server.
        for raw in [&one, &two, &three] {
            let stored = fixture.archive.read_message(&ContentHash::of(raw)).unwrap();
            assert_eq!(&stored, raw);
        }
        let inbox = fixture.folder("INBOX");
        let locations = fixture.archive.locations(inbox.id).unwrap();
        assert_eq!(locations.len(), 3);
        assert_eq!(locations[0].hash, ContentHash::of(&one));
        assert_eq!(locations[0].flags, vec!["\\Seen"]);
        assert_eq!(locations[0].internal_date, Some(RECEIVED));
        assert_eq!(locations[1].flags, Vec::<String>::new());
        assert_eq!(locations[2].flags, vec!["\\Flagged", "\\Seen"]);
        assert_eq!(inbox.last_uid, locations[2].uid);

        // Nothing changed on the server: nothing to do, and the messages are
        // still unread there.
        assert_eq!(
            fixture.sync("INBOX").await,
            FolderReport {
                on_server: 3,
                ..FolderReport::default()
            }
        );

        let four = message("četvrta");
        fixture.append("INBOX", &[], &four).await;
        let third = fixture.sync("INBOX").await;
        assert_eq!(
            third,
            FolderReport {
                fetched: 1,
                fetched_bytes: four.len() as u64,
                on_server: 4,
                ..FolderReport::default()
            }
        );
        assert_eq!(fixture.archive.stats().unwrap().messages, 4);
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn flag_changes_and_deletions_on_the_server_are_recorded() {
        let mut fixture = Fixture::new("sync-changes").await;
        let (kept, deleted) = (message("ostaje"), message("briše se"));
        fixture.append("INBOX", &[], &kept).await;
        fixture.append("INBOX", &[], &deleted).await;
        fixture.select(&["INBOX"]).await;
        fixture.sync("INBOX").await;
        let inbox = fixture.folder("INBOX");
        let before = fixture.archive.locations(inbox.id).unwrap();

        fixture
            .store("INBOX", before[0].uid, "+FLAGS (\\Seen \\Answered)")
            .await;
        fixture
            .store("INBOX", before[1].uid, "+FLAGS (\\Deleted)")
            .await;
        fixture.expunge().await;

        let report = fixture.sync("INBOX").await;
        assert_eq!(
            report,
            FolderReport {
                flags_changed: 1,
                gone: 1,
                on_server: 1,
                ..FolderReport::default()
            }
        );
        let after = fixture.archive.locations(inbox.id).unwrap();
        assert_eq!(after[0].flags, vec!["\\Answered", "\\Seen"]);
        assert_eq!(after[0].gone_at, None);
        assert!(after[1].gone_at.is_some());
        // Deleted on the server, still in the archive.
        assert_eq!(
            fixture
                .archive
                .read_message(&ContentHash::of(&deleted))
                .unwrap(),
            deleted
        );
        assert_eq!(
            fixture.sync("INBOX").await,
            FolderReport {
                on_server: 1,
                ..FolderReport::default()
            }
        );
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn messages_are_fetched_and_committed_in_batches() {
        let mut fixture = Fixture::new("sync-batches").await;
        for number in 0..5 {
            fixture
                .append("INBOX", &[], &message(&format!("poruka {number}")))
                .await;
        }
        fixture.select(&["INBOX"]).await;
        let folder = fixture.folder("INBOX");
        let options = SyncOptions {
            batch_messages: 2,
            ..SyncOptions::default()
        };

        let mut updates = Vec::new();
        let report = sync_folder(
            &mut fixture.archive,
            &mut fixture.connection,
            &folder,
            &options,
            &mut |update| updates.push((update.fetched, update.to_fetch)),
        )
        .await
        .unwrap();

        assert_eq!(report.fetched, 5);
        assert_eq!(updates, vec![(0, 5), (2, 5), (4, 5), (5, 5)]);

        // A byte limit smaller than any message still makes progress.
        let mut fixture = Fixture::new("sync-tiny-batches").await;
        fixture.append("INBOX", &[], &message("a")).await;
        fixture.append("INBOX", &[], &message("b")).await;
        fixture.select(&["INBOX"]).await;
        let tiny = SyncOptions {
            batch_bytes: 1,
            ..SyncOptions::default()
        };
        assert_eq!(fixture.sync_with("INBOX", &tiny).await.fetched, 2);
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn a_cancelled_sync_keeps_what_it_fetched_and_the_next_one_finishes() {
        let mut fixture = Fixture::new("sync-cancel").await;
        for number in 0..5 {
            fixture
                .append("INBOX", &[], &message(&format!("poruka {number}")))
                .await;
        }
        fixture.select(&["INBOX"]).await;
        let folder = fixture.folder("INBOX");
        let options = SyncOptions {
            batch_messages: 2,
            ..SyncOptions::default()
        };
        // Ask it to stop as soon as the first batch is in.
        let cancel = options.cancel.clone();
        let report = sync_folder(
            &mut fixture.archive,
            &mut fixture.connection,
            &folder,
            &options,
            &mut |update| {
                if update.fetched > 0 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        )
        .await
        .unwrap();

        assert!(report.cancelled);
        assert_eq!(report.fetched, 2);
        assert_eq!(fixture.archive.stats().unwrap().messages, 2);

        let rest = fixture.sync("INBOX").await;
        assert!(!rest.cancelled);
        assert_eq!(rest.fetched, 3);
        assert_eq!(fixture.archive.stats().unwrap().messages, 5);
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn an_account_sync_covers_selected_folders_and_stores_shared_messages_once() {
        let mut fixture = Fixture::new("sync-account").await;
        let shared = message("u dvije mape");
        fixture.append("INBOX", &[], &shared).await;
        fixture.append("Sent", &["\\Seen"], &shared).await;
        fixture.append("Drafts", &[], &message("skica")).await;
        fixture.select(&["INBOX", "Sent"]).await;

        let outcomes = sync_account(
            &mut fixture.archive,
            &mut fixture.connection,
            fixture.account,
            &SyncOptions::default(),
            &mut |_, _| {},
        )
        .await
        .unwrap();

        let synced: Vec<&str> = outcomes
            .iter()
            .map(|outcome| outcome.folder.path.as_str())
            .collect();
        assert_eq!(synced, vec!["INBOX", "Sent"]);
        for outcome in &outcomes {
            assert_eq!(outcome.result.as_ref().unwrap().fetched, 1);
        }
        let stats = fixture.archive.stats().unwrap();
        assert_eq!(stats.messages, 1);
        assert_eq!(stats.locations, 2);
        assert!(fixture.archive.packs().verify().unwrap().is_ok());
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn a_folder_that_left_the_server_is_no_failure_and_is_archived_again_if_it_returns() {
        let mut fixture = Fixture::new("sync-folder-gone").await;
        fixture.connection.create_folder("Projekt").await.unwrap();
        fixture.connection.create_folder("Nikad").await.unwrap();
        let (one, two) = (message("prva u projektu"), message("druga u projektu"));
        fixture.append("Projekt", &[], &one).await;
        fixture.append("Projekt", &["\\Seen"], &two).await;
        fixture.append("INBOX", &[], &message("u sandučiću")).await;
        fixture.select(&["INBOX", "Projekt"]).await;
        let sync = async |fixture: &mut Fixture| {
            sync_account(
                &mut fixture.archive,
                &mut fixture.connection,
                fixture.account,
                &SyncOptions::default(),
                &mut |_, _| {},
            )
            .await
            .unwrap()
        };
        sync(&mut fixture).await;
        let project = fixture.folder("Projekt");
        let before = fixture.archive.locations(project.id).unwrap();
        assert_eq!(before.len(), 2);

        // The server drops a connection whose open folder is deleted.
        fixture.connection.examine("INBOX").await.unwrap();
        for name in ["Projekt", "Nikad"] {
            fixture.connection.session.delete(name).await.unwrap();
        }
        let outcomes = sync(&mut fixture).await;
        let left: Vec<(&str, FolderReport)> = outcomes
            .iter()
            .filter_map(|outcome| {
                let report = *outcome.result.as_ref().unwrap();
                report
                    .left_server
                    .then_some((outcome.folder.path.as_str(), report))
            })
            .collect();
        // Said once, for the folder that was archived; the other only stops
        // waiting for a decision.
        assert_eq!(left.len(), 1);
        assert_eq!((left[0].0, left[0].1.gone), ("Projekt", 2));
        assert!(fixture.folder("Projekt").gone_at.is_some());
        assert!(fixture.folder("Nikad").gone_at.is_some());
        assert!(
            fixture
                .archive
                .locations(project.id)
                .unwrap()
                .iter()
                .all(|location| location.gone_at.is_some())
        );
        assert_eq!(fixture.archive.stats().unwrap().messages, 3);

        // The next sync has nothing to say about it.
        let outcomes = sync(&mut fixture).await;
        let synced: Vec<&str> = outcomes
            .iter()
            .map(|outcome| outcome.folder.path.as_str())
            .collect();
        assert_eq!(synced, vec!["INBOX"]);

        // A folder of that name is made again: it is the archived folder,
        // and what is in it now is archived without asking again.
        fixture.connection.create_folder("Projekt").await.unwrap();
        fixture.append("Projekt", &[], &one).await;
        let outcomes = sync(&mut fixture).await;
        let report = outcomes
            .iter()
            .find(|outcome| outcome.folder.path == "Projekt")
            .unwrap()
            .result
            .as_ref()
            .unwrap();
        assert_eq!((report.fetched, report.left_server), (1, false));
        assert_eq!(fixture.folder("Projekt").gone_at, None);
        let live = fixture
            .archive
            .locations(project.id)
            .unwrap()
            .iter()
            .filter(|location| location.gone_at.is_none())
            .count();
        assert_eq!(live, 1);
        assert_eq!(fixture.archive.stats().unwrap().messages, 3);
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn a_folder_recreated_on_the_server_is_scanned_afresh_without_storing_twice() {
        let mut fixture = Fixture::new("sync-uidvalidity").await;
        let (old, both) = (message("samo stara"), message("u obje"));
        fixture.connection.create_folder("Projekt").await.unwrap();
        fixture.append("Projekt", &[], &old).await;
        fixture.append("Projekt", &[], &both).await;
        fixture.select(&["Projekt"]).await;
        assert_eq!(fixture.sync("Projekt").await.fetched, 2);
        let first_validity = fixture.folder("Projekt").uidvalidity;

        // Dovecot drops a session whose open folder is deleted, so leave it.
        fixture.connection.examine("INBOX").await.unwrap();
        fixture.connection.session.delete("Projekt").await.unwrap();
        fixture.connection.create_folder("Projekt").await.unwrap();
        fixture.append("Projekt", &[], &both).await;

        let report = fixture.sync("Projekt").await;
        assert!(report.uidvalidity_changed);
        assert_eq!(report.fetched, 1);

        let folder = fixture.folder("Projekt");
        assert_ne!(folder.uidvalidity, first_validity);
        let locations = fixture.archive.locations(folder.id).unwrap();
        let live: Vec<_> = locations
            .iter()
            .filter(|location| location.gone_at.is_none())
            .collect();
        assert_eq!(locations.len(), 3);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].hash, ContentHash::of(&both));
        assert_eq!(live[0].uidvalidity, folder.uidvalidity.unwrap());
        // Both messages are kept, each stored once.
        assert_eq!(fixture.archive.stats().unwrap().messages, 2);
        assert_eq!(
            fixture
                .archive
                .read_message(&ContentHash::of(&old))
                .unwrap(),
            old
        );
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn a_sync_survives_reopening_the_archive_and_rebuilding_the_database() {
        let mut fixture = Fixture::new("sync-rebuild").await;
        fixture
            .append("INBOX", &["\\Seen"], &message("jedna"))
            .await;
        fixture.append("INBOX", &[], &message("dvije")).await;
        fixture.select(&["INBOX"]).await;
        fixture.sync("INBOX").await;
        let dir = fixture.archive.dir().to_path_buf();
        let inbox = fixture.folder("INBOX");
        let before = fixture.archive.locations(inbox.id).unwrap();

        let Fixture {
            _dir,
            archive,
            mut connection,
            ..
        } = fixture;
        drop(archive);
        let mut archive = Archive::rebuild(&dir).unwrap();
        assert!(archive.replay_report().problems.is_empty());
        assert_eq!(archive.locations(inbox.id).unwrap(), before);

        // The rebuilt archive knows it is up to date.
        let folder = archive
            .folders(inbox.account_id)
            .unwrap()
            .into_iter()
            .find(|folder| folder.id == inbox.id)
            .unwrap();
        let report = sync_folder(
            &mut archive,
            &mut connection,
            &folder,
            &SyncOptions::default(),
            &mut |_| {},
        )
        .await
        .unwrap();
        assert_eq!(
            report,
            FolderReport {
                on_server: 2,
                ..FolderReport::default()
            }
        );
    }
}
