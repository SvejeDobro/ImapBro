//! Mail files in and out of the archive: `.eml` directories and mbox files.
//!
//! Imported mail has no server, so it goes into a local account
//! ([`Archive::add_local_account`]). There it looks like any other archived
//! mail: every message has a location in a folder. The folder's UIDVALIDITY is
//! always 1 and its UIDs are simply handed out in the order of arrival.
//!
//! Export writes messages as the bytes the archive holds. Everything a folder
//! has ever held is exported, including what has since been deleted on the
//! server: that is archived mail like the rest, and a user who exports a
//! folder wants all of it. Messages deleted from the archive itself are gone
//! and are not exported.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use mail_parser::{DateTime, MessageParser};
use rusqlite::params;

use crate::archive::{Account, ArchiveError, Batch, Event, Folder, Scope, now};
use crate::imap::{self, mutf7};
use crate::{Archive, ContentHash};

/// Most messages committed to the archive in one go.
const BATCH_MESSAGES: usize = 200;
/// Most message bytes held before a commit, so that a run of large messages
/// does not pile up in memory.
const BATCH_BYTES: usize = 32 * 1024 * 1024;
/// Messages written between two progress reports of an export.
const EXPORT_PROGRESS_EVERY: u64 = 50;
/// Failures described in a report; the rest are only counted.
const MAX_REASONS: usize = 20;
/// Longest subject, in characters, that goes into a file name.
const MAX_SUBJECT_CHARS: usize = 100;
/// Longest folder or account name, in characters, used as a directory name.
const MAX_COMPONENT_CHARS: usize = 120;
/// Folder for `.eml` files of a directory that has no name of its own (a
/// drive's root).
const UNNAMED_FOLDER: &str = "Imported";

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("I/O error on {}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{0} is an IMAP account; mail files can only be imported into a local account")]
    NotLocal(String),
    #[error("{} is not an mbox file", .0.display())]
    NotMbox(PathBuf),
    #[error("folder {0} is not in the archive")]
    UnknownFolder(i64),
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> TransferError + '_ {
    move |source| TransferError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// What an import is busy with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportStage {
    /// Reading mail files into the archive.
    Reading,
    /// Indexing what was read, so that search finds it.
    Indexing,
}

/// How far an import has got.
///
/// While reading a directory of `.eml` files, `done` and `total` count files.
/// While reading an mbox they count bytes of the file, because nobody knows
/// how many messages an mbox holds before it has been read to the end. While
/// indexing they count messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportProgress {
    pub stage: ImportStage,
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImportReport {
    /// Messages that got a place in a folder they were not in before.
    pub imported: u64,
    /// Messages their folder already had; importing twice adds nothing.
    pub already_there: u64,
    /// Messages the user deleted from the archive earlier. They stay deleted.
    pub skipped_deleted: u64,
    /// The first failures, each with the file and the reason.
    pub failed: Vec<(PathBuf, String)>,
    /// All failures, including those `failed` has no room for.
    pub failed_count: u64,
    /// Folders the import read mail into, new or not.
    pub folders: usize,
}

impl ImportReport {
    fn fail(&mut self, path: &Path, reason: String) {
        self.failed_count += 1;
        if self.failed.len() < MAX_REASONS {
            self.failed.push((path.to_path_buf(), reason));
        }
    }
}

/// A folder of a local account that an import is filling.
struct Target {
    id: i64,
    next_uid: u32,
    /// Every message the folder has ever had a location for.
    known: HashSet<ContentHash>,
}

/// The import of one directory or file: the report and the batch on its way
/// to the archive.
struct Importer<'a> {
    archive: &'a mut Archive,
    account_id: i64,
    report: ImportReport,
    batch: Batch,
    batch_messages: usize,
    batch_bytes: usize,
    at: i64,
}

impl<'a> Importer<'a> {
    fn new(archive: &'a mut Archive, account_id: i64) -> Result<Self, TransferError> {
        let accounts = archive.accounts()?;
        let account = accounts
            .iter()
            .find(|account| account.id == account_id)
            .ok_or(ArchiveError::UnknownAccount(account_id))?;
        // A sync of an IMAP account would declare everything imported into it
        // gone from the server, and its UIDs would collide with the server's.
        if !account.is_local() {
            return Err(TransferError::NotLocal(account.name.clone()));
        }
        Ok(Self {
            archive,
            account_id,
            report: ImportReport::default(),
            batch: Batch::new(),
            batch_messages: 0,
            batch_bytes: 0,
            at: now(),
        })
    }

    /// Finds or makes the folder with this (decoded) name and marks it as
    /// archived, which is what makes the app list it.
    fn folder(&mut self, name: &str) -> Result<Target, TransferError> {
        let path = mutf7::encode(name);
        let id = self
            .archive
            .see_folder(self.account_id, &path, Some("/"), None)?;
        let folders = self.archive.folders(self.account_id)?;
        let folder = folders
            .iter()
            .find(|folder| folder.id == id)
            .ok_or(TransferError::UnknownFolder(id))?;

        let mut setup = Batch::new();
        if folder.uidvalidity != Some(1) {
            setup.push(Event::UidValiditySet {
                folder_id: id,
                uidvalidity: 1,
                at: self.at,
            });
        }
        if !folder.selected || !folder.decided {
            setup.push(Event::FolderSelected { id, selected: true });
        }
        if !setup.is_empty() {
            self.archive.commit(setup)?;
        }
        self.report.folders += 1;
        Ok(Target {
            id,
            next_uid: match folder.uidvalidity {
                Some(1) => folder.last_uid + 1,
                _ => 1,
            },
            known: self.archive.hashes_by_uid(id, 1)?.into_values().collect(),
        })
    }

    /// Puts one message into the folder, unless it is there already or the
    /// user has deleted it from the archive.
    fn add(
        &mut self,
        target: &mut Target,
        raw: Vec<u8>,
        fallback_date: Option<i64>,
    ) -> Result<(), TransferError> {
        let hash = ContentHash::of(&raw);
        // Asked before anything else: a deleted message keeps its locations,
        // so it would otherwise pass for one that is already there. `commit`
        // would not store it, and a location for it would point at nothing.
        if self.archive.is_deleted(&hash)? {
            self.report.skipped_deleted += 1;
            return Ok(());
        }
        if !target.known.insert(hash) {
            self.report.already_there += 1;
            return Ok(());
        }
        let internal_date = envelope(&raw)
            .date
            .map(|date| date.to_timestamp())
            .or(fallback_date);
        self.batch_messages += 1;
        self.batch_bytes += raw.len();
        self.batch.add_message(raw);
        self.batch.push(Event::LocationSeen {
            folder_id: target.id,
            uidvalidity: 1,
            uid: target.next_uid,
            hash,
            // Nothing in a mail file says whether it was read. Imported mail
            // is old mail; a folder full of unread messages would be noise.
            flags: vec!["\\Seen".to_owned()],
            internal_date,
            at: self.at,
        });
        target.next_uid += 1;
        self.report.imported += 1;
        Ok(())
    }

    fn is_full(&self) -> bool {
        self.batch_messages >= BATCH_MESSAGES || self.batch_bytes >= BATCH_BYTES
    }

    fn flush(&mut self) -> Result<(), TransferError> {
        self.batch_messages = 0;
        self.batch_bytes = 0;
        let batch = std::mem::take(&mut self.batch);
        if !batch.is_empty() {
            self.archive.commit(batch)?;
        }
        Ok(())
    }
}

/// Indexes what an import stored, whether the import got to its end or not:
/// what did get in should be findable.
fn finish_import(
    archive: &mut Archive,
    read: Result<ImportReport, TransferError>,
    progress: &mut dyn FnMut(ImportProgress),
) -> Result<ImportReport, TransferError> {
    let indexed = archive.index_pending(&mut |indexing| {
        progress(ImportProgress {
            stage: ImportStage::Indexing,
            done: indexing.indexed,
            total: indexing.to_index,
        });
    });
    let report = read?;
    indexed?;
    Ok(report)
}

/// Imports every `.eml` file below `dir` into a local account.
///
/// Each sub-directory that holds `.eml` files becomes a folder named by its
/// path relative to `dir`, levels joined with `/`; files directly in `dir` go
/// to a folder named after `dir` itself. A file that cannot be read, or is
/// empty, is reported and does not stop the import. Importing the same
/// directory again adds nothing.
///
/// A message's received date is its Date header, or the file's modification
/// time if it has none that can be read.
pub fn import_eml_dir(
    archive: &mut Archive,
    account_id: i64,
    dir: &Path,
    progress: &mut dyn FnMut(ImportProgress),
) -> Result<ImportReport, TransferError> {
    let read = read_eml_dir(archive, account_id, dir, progress);
    finish_import(archive, read, progress)
}

fn read_eml_dir(
    archive: &mut Archive,
    account_id: i64,
    dir: &Path,
    progress: &mut dyn FnMut(ImportProgress),
) -> Result<ImportReport, TransferError> {
    let mut importer = Importer::new(archive, account_id)?;
    let mut found = Vec::new();
    collect_eml(dir, &[], &mut found, &mut importer.report).map_err(io_error(dir))?;

    let total: u64 = found.iter().map(|(_, files)| files.len() as u64).sum();
    let mut done = 0u64;
    let mut report_progress = |done| {
        progress(ImportProgress {
            stage: ImportStage::Reading,
            done,
            total,
        });
    };
    report_progress(0);
    for (components, files) in found {
        let name = if components.is_empty() {
            own_name(dir)
        } else {
            components.join("/")
        };
        let mut target = importer.folder(&name)?;
        for file in files {
            match read_eml(&file) {
                Ok((raw, modified)) => importer.add(&mut target, raw, modified)?,
                Err(reason) => importer.report.fail(&file, reason),
            }
            done += 1;
            // Also when nothing is waiting to be committed: a second import
            // of a large directory stores nothing but still takes its time.
            if importer.is_full() || done.is_multiple_of(BATCH_MESSAGES as u64) {
                importer.flush()?;
                report_progress(done);
            }
        }
        importer.flush()?;
    }
    report_progress(total);
    Ok(importer.report)
}

/// The `.eml` files of `dir` and of everything below it, one entry per
/// directory that has any, in name order. A sub-directory that cannot be
/// listed is reported as a failure; only `dir` itself must be readable.
fn collect_eml(
    dir: &Path,
    components: &[String],
    found: &mut Vec<(Vec<String>, Vec<PathBuf>)>,
    report: &mut ImportReport,
) -> io::Result<()> {
    let mut files = Vec::new();
    let mut directories = Vec::new();
    let mut failure = None;
    for entry in fs::read_dir(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                failure = Some(error);
                break;
            }
        };
        let path = entry.path();
        let is_eml = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("eml"));
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => directories.push(path),
            Ok(kind) if kind.is_file() && is_eml => files.push(path),
            // A link to a file is followed, a link to a directory is not: it
            // could lead back up and never end.
            Ok(kind) if kind.is_symlink() && is_eml && path.is_file() => files.push(path),
            Ok(_) => {}
            Err(error) => report.fail(&path, error.to_string()),
        }
    }
    files.sort();
    directories.sort();
    if !files.is_empty() {
        found.push((components.to_vec(), files));
    }
    for directory in directories {
        let name = directory
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut below = components.to_vec();
        below.push(name);
        if let Err(error) = collect_eml(&directory, &below, found, report) {
            report.fail(&directory, error.to_string());
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// The last component of a directory's path, for naming a folder after it.
fn own_name(dir: &Path) -> String {
    // `.` and `mail/..` have no last component until they are resolved.
    let resolved = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    resolved
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| UNNAMED_FOLDER.to_owned())
}

/// A message file's bytes and its modification time, or why it is no use.
fn read_eml(path: &Path) -> Result<(Vec<u8>, Option<i64>), String> {
    let raw = fs::read(path).map_err(|error| error.to_string())?;
    if raw.is_empty() {
        return Err("the file is empty".to_owned());
    }
    Ok((raw, modified_at(path)))
}

fn modified_at(path: &Path) -> Option<i64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let since_epoch = modified.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(since_epoch.as_secs()).ok()
}

/// Imports the messages of an mbox file into the folder `folder` (a decoded
/// name; `/` separates levels) of a local account.
///
/// The file is read as a stream, one message in memory at a time. Importing
/// the same file again adds nothing.
///
/// Both common dialects are read: a message starts at a line that begins with
/// `From ` at the start of the file or after an empty line, and a line of `>`
/// characters followed by `From ` loses one `>` (mboxrd; for a file written
/// as mboxo, which quotes only bare `From `, this is the same thing unless
/// the mail itself had a `>From ` line).
///
/// Line endings are left exactly as they are in the file. An mbox written on
/// Unix has bare LF where the message had CRLF on the wire, and turning them
/// back would often be right; but it would be a guess, it would change mail
/// that really was stored that way, and it would break the one promise that
/// can be kept: what [`export_mbox`] wrote comes back byte for byte, with the
/// same hash. So the archive holds what the file held.
///
/// A message's received date is its Date header, or else the date on its
/// `From ` line, or else the file's modification time.
pub fn import_mbox(
    archive: &mut Archive,
    account_id: i64,
    file: &Path,
    folder: &str,
    progress: &mut dyn FnMut(ImportProgress),
) -> Result<ImportReport, TransferError> {
    let read = read_mbox(archive, account_id, file, folder, progress);
    finish_import(archive, read, progress)
}

fn read_mbox(
    archive: &mut Archive,
    account_id: i64,
    file: &Path,
    folder: &str,
    progress: &mut dyn FnMut(ImportProgress),
) -> Result<ImportReport, TransferError> {
    let mut importer = Importer::new(archive, account_id)?;
    let input = File::open(file).map_err(io_error(file))?;
    let total = input.metadata().map_err(io_error(file))?.len();
    let modified = modified_at(file);
    let mut reader = MboxReader::new(BufReader::new(input))
        .map_err(io_error(file))?
        .ok_or_else(|| TransferError::NotMbox(file.to_path_buf()))?;

    let mut report_progress = |done: u64| {
        progress(ImportProgress {
            stage: ImportStage::Reading,
            done: done.min(total),
            total,
        });
    };
    report_progress(0);
    let mut target = importer.folder(folder)?;
    let mut number = 0u64;
    while let Some(message) = reader.next_message().map_err(io_error(file))? {
        number += 1;
        if message.raw.is_empty() {
            importer
                .report
                .fail(file, format!("message {number} is empty"));
        } else {
            let fallback = separator_date(&message.separator).or(modified);
            importer.add(&mut target, message.raw, fallback)?;
        }
        if importer.is_full() || number.is_multiple_of(BATCH_MESSAGES as u64) {
            importer.flush()?;
            report_progress(reader.bytes_read);
        }
    }
    importer.flush()?;
    report_progress(total);
    Ok(importer.report)
}

/// One message out of an mbox file.
struct MboxMessage {
    /// The `From ` line that introduced it.
    separator: Vec<u8>,
    /// The message, unquoted, without the empty line that ends it in the file.
    raw: Vec<u8>,
}

/// Reads an mbox file a message at a time.
struct MboxReader<R> {
    input: R,
    /// The `From ` line of the message that is read next, already consumed.
    separator: Option<Vec<u8>>,
    bytes_read: u64,
}

impl<R: BufRead> MboxReader<R> {
    /// Reads up to the first message. `None` if the input does not begin
    /// with a `From ` line, which means it is not an mbox; an input with
    /// nothing in it is an mbox without messages.
    fn new(mut input: R) -> io::Result<Option<Self>> {
        let mut bytes_read = 0;
        let mut line = Vec::new();
        loop {
            line.clear();
            let length = input.read_until(b'\n', &mut line)?;
            bytes_read += length as u64;
            if length == 0 {
                line.clear();
                break;
            }
            if !is_blank(&line) {
                break;
            }
        }
        if !line.is_empty() && !line.starts_with(b"From ") {
            return Ok(None);
        }
        Ok(Some(Self {
            input,
            separator: (!line.is_empty()).then_some(line),
            bytes_read,
        }))
    }

    fn next_message(&mut self) -> io::Result<Option<MboxMessage>> {
        let Some(separator) = self.separator.take() else {
            return Ok(None);
        };
        let mut raw = Vec::new();
        let mut line = Vec::new();
        // Length of the last line read if it was empty, else 0.
        let mut blank_tail = 0;
        loop {
            line.clear();
            let length = self.input.read_until(b'\n', &mut line)?;
            if length == 0 {
                break;
            }
            self.bytes_read += length as u64;
            if blank_tail > 0 && line.starts_with(b"From ") {
                self.separator = Some(line);
                break;
            }
            blank_tail = if is_blank(&line) { line.len() } else { 0 };
            raw.extend_from_slice(unquoted(&line));
        }
        // The empty line before the next `From ` line, or before the end of
        // the file, is the format's and not the message's.
        raw.truncate(raw.len() - blank_tail);
        Ok(Some(MboxMessage { separator, raw }))
    }
}

fn is_blank(line: &[u8]) -> bool {
    line == b"\n" || line == b"\r\n"
}

/// Whether the line is `From ` behind any number of `>`: what mboxrd quotes.
fn is_from_line(line: &[u8]) -> bool {
    let quotes = line.iter().take_while(|byte| **byte == b'>').count();
    line[quotes..].starts_with(b"From ")
}

/// The line as it was before an mbox writer quoted it.
fn unquoted(line: &[u8]) -> &[u8] {
    if line.first() == Some(&b'>') && is_from_line(line) {
        &line[1..]
    } else {
        line
    }
}

/// The date at the end of a `From ` line (`From ana@example.com Mon Jan  5
/// 10:00:00 2026`), taken as UTC.
fn separator_date(separator: &[u8]) -> Option<i64> {
    let text = String::from_utf8_lossy(separator);
    // "From", the sender, the day of the week; then the date itself.
    let mut words = text.split_ascii_whitespace().skip(3);
    let month = words.next()?;
    let month = MONTHS
        .iter()
        .position(|name| name.eq_ignore_ascii_case(month))?;
    let day = words.next()?.parse().ok()?;
    let mut time = words.next()?.split(':');
    let hour = time.next()?.parse().ok()?;
    let minute = time.next()?.parse().ok()?;
    let second = time.next().map_or(Some(0), |second| second.parse().ok())?;
    // Some writers put a time zone between the time and the year.
    let year = words
        .find(|word| word.len() == 4 && word.bytes().all(|byte| byte.is_ascii_digit()))?
        .parse()
        .ok()?;
    let date = DateTime {
        year,
        month: month as u8 + 1,
        day,
        hour,
        minute,
        second,
        tz_before_gmt: false,
        tz_hour: 0,
        tz_minute: 0,
    };
    date.is_valid().then(|| date.to_timestamp())
}

/// The few headers that naming and dating a mail file needs.
#[derive(Debug, Default)]
struct Envelope {
    /// The Date header as written, with the sender's time zone.
    date: Option<DateTime>,
    subject: Option<String>,
    sender: Option<String>,
}

fn envelope(raw: &[u8]) -> Envelope {
    let Some(message) = MessageParser::new().parse_headers(raw) else {
        return Envelope::default();
    };
    Envelope {
        date: message.date().filter(|date| date.is_valid()),
        subject: message.subject().map(str::to_owned),
        sender: message
            .from()
            .into_iter()
            .flat_map(|list| list.mailboxes())
            .find_map(|mailbox| mailbox.address())
            .map(str::to_owned),
    }
}

/// Which messages an export writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportScope {
    /// Every folder of every account.
    All,
    /// Every folder of the account with this id.
    Account(i64),
    /// The folder with this id.
    Folder(i64),
    /// These messages, without regard to the folders they are in.
    Messages(Vec<ContentHash>),
}

/// How far an export has got, in messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportProgress {
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExportReport {
    /// Messages written. A message that is in two exported folders is
    /// written, and counted, in both.
    pub exported: u64,
    /// The first failures: the hash of a message that could not be read from
    /// the archive, and why.
    pub failed: Vec<(String, String)>,
    /// All failures, including those `failed` has no room for.
    pub failed_count: u64,
    /// Files created.
    pub files: usize,
}

impl ExportReport {
    fn fail(&mut self, hash: &ContentHash, reason: String) {
        self.failed_count += 1;
        if self.failed.len() < MAX_REASONS {
            self.failed.push((hash.to_string(), reason));
        }
    }
}

/// The messages that go to one place: a folder's, or the hand-picked ones.
struct Source {
    /// Directories below the export directory that lead to the place: the
    /// account and the folder's levels. Empty for hand-picked messages.
    components: Vec<String>,
    /// Each message with the date it was received, oldest first.
    messages: Vec<(ContentHash, Option<i64>)>,
}

/// What the scope covers, folder by folder. Folders with nothing in them are
/// left out, so that an export does not litter the disk with empty ones.
fn sources(archive: &Archive, scope: &ExportScope) -> Result<Vec<Source>, TransferError> {
    if let ExportScope::Messages(hashes) = scope {
        let mut seen = HashSet::new();
        let mut messages = Vec::new();
        for hash in hashes {
            if seen.insert(*hash) {
                messages.push((*hash, received_at(archive, hash)?));
            }
        }
        return Ok(vec![Source {
            components: Vec::new(),
            messages,
        }]);
    }

    let accounts = archive.accounts()?;
    let directories = account_directories(&accounts);
    let mut chosen: Vec<(&Account, Folder)> = Vec::new();
    for account in &accounts {
        match scope {
            ExportScope::Account(id) if *id != account.id => continue,
            _ => {}
        }
        for folder in archive.folders(account.id)? {
            match scope {
                ExportScope::Folder(id) if *id != folder.id => {}
                _ => chosen.push((account, folder)),
            }
        }
    }
    match scope {
        ExportScope::Account(id) if !accounts.iter().any(|account| account.id == *id) => {
            return Err(ArchiveError::UnknownAccount(*id).into());
        }
        ExportScope::Folder(id) if chosen.is_empty() => {
            return Err(TransferError::UnknownFolder(*id));
        }
        _ => {}
    }

    let mut sources = Vec::new();
    for (account, folder) in chosen {
        let messages: Vec<_> = archive
            .restorable(folder.id, Scope::Everything)?
            .into_iter()
            .map(|item| (item.hash, item.internal_date))
            .collect();
        if messages.is_empty() {
            continue;
        }
        let mut components = vec![directories[&account.id].clone()];
        components.extend(folder_components(&folder));
        sources.push(Source {
            components,
            messages,
        });
    }
    Ok(sources)
}

/// A directory name for each account: its name made safe, and told apart from
/// the others if two accounts have the same one.
fn account_directories(accounts: &[Account]) -> HashMap<i64, String> {
    let mut taken = HashSet::new();
    let mut directories = HashMap::new();
    for account in accounts {
        let base = safe_component(&account.name);
        let mut name = base.clone();
        let mut number = 2;
        // Compared without case, as Windows and macOS compare file names.
        while !taken.insert(name.to_lowercase()) {
            name = format!("{base} ({number})");
            number += 1;
        }
        directories.insert(account.id, name);
    }
    directories
}

/// A folder's levels as directory names.
fn folder_components(folder: &Folder) -> Vec<String> {
    let display = imap::display_name(&folder.path);
    match folder.delimiter.as_deref() {
        Some(delimiter) if !delimiter.is_empty() => {
            display.split(delimiter).map(safe_component).collect()
        }
        _ => vec![safe_component(&display)],
    }
}

/// When the archive first learned of the message being received: the latest
/// of the dates its locations carry.
fn received_at(archive: &Archive, hash: &ContentHash) -> Result<Option<i64>, TransferError> {
    let date = archive.db.query_row(
        "SELECT MAX(internal_date) FROM locations WHERE message_hash = ?1",
        params![hash.as_bytes().as_slice()],
        |row| row.get(0),
    );
    Ok(date.map_err(ArchiveError::from)?)
}

fn total_messages(sources: &[Source]) -> u64 {
    sources
        .iter()
        .map(|source| source.messages.len() as u64)
        .sum()
}

fn make_directory(path: &Path) -> Result<(), TransferError> {
    fs::create_dir_all(path).map_err(io_error(path))
}

/// Writes each message of the scope to a file of its own, as the bytes the
/// archive holds: `dir/<account>/<folder>/<levels>/<date> <subject>.eml`, or
/// straight into `dir` for [`ExportScope::Messages`].
///
/// The date in a file name is the Date header as its sender wrote it (their
/// clock, not UTC), which is what the user sees on the message; without a
/// Date header it is the time the message was received, in UTC. Nothing that
/// exists is overwritten: a name that is taken gets ` (2)`, ` (3)` and so on.
///
/// A message that cannot be read from the archive is reported and skipped; a
/// file that cannot be written stops the export.
pub fn export_eml(
    archive: &Archive,
    scope: &ExportScope,
    dir: &Path,
    progress: &mut dyn FnMut(ExportProgress),
) -> Result<ExportReport, TransferError> {
    let sources = sources(archive, scope)?;
    let total = total_messages(&sources);
    let mut report = ExportReport::default();
    let mut done = 0u64;
    make_directory(dir)?;
    progress(ExportProgress { done, total });
    for source in &sources {
        let directory = source
            .components
            .iter()
            .fold(dir.to_path_buf(), |path, component| path.join(component));
        make_directory(&directory)?;
        let mut names = UniqueNames::default();
        for (hash, received) in &source.messages {
            match archive.read_message(hash) {
                Ok(raw) => {
                    let stem = file_stem(&envelope(&raw), *received, hash);
                    let (mut file, path) = names.create(&directory, &stem, "eml")?;
                    file.write_all(&raw).map_err(io_error(&path))?;
                    report.exported += 1;
                    report.files += 1;
                }
                Err(error) => report.fail(hash, crate::error_chain(&error)),
            }
            done += 1;
            if done.is_multiple_of(EXPORT_PROGRESS_EVERY) {
                progress(ExportProgress { done, total });
            }
        }
    }
    progress(ExportProgress { done: total, total });
    Ok(report)
}

/// Writes the scope as mbox files, one per folder:
/// `dir/<account>/<levels>/<folder>.mbox`, or `dir/messages.mbox` for
/// [`ExportScope::Messages`]. Nothing that exists is overwritten.
///
/// The dialect is mboxrd: every line that is `From ` behind any number of `>`
/// gets one more `>`, which a reader takes off again, so such lines come back
/// exactly. Each message follows a `From <sender> <date in UTC>` line and is
/// followed by an empty line. The message's bytes are otherwise written as
/// they are, CRLF included, and [`import_mbox`] reads them back unchanged,
/// with the same hash.
///
/// What mbox cannot carry: a message that does not end with a line break
/// gains one (the format has no other way to end it); and flags and the
/// received date are not part of the message, so they are lost, except that
/// the date on the `From ` line stands in for a missing Date header.
pub fn export_mbox(
    archive: &Archive,
    scope: &ExportScope,
    dir: &Path,
    progress: &mut dyn FnMut(ExportProgress),
) -> Result<ExportReport, TransferError> {
    let sources = sources(archive, scope)?;
    let total = total_messages(&sources);
    let mut report = ExportReport::default();
    let mut done = 0u64;
    make_directory(dir)?;
    progress(ExportProgress { done, total });
    for source in &sources {
        let (directory, stem) = match source.components.split_last() {
            Some((folder, above)) => (
                above
                    .iter()
                    .fold(dir.to_path_buf(), |path, component| path.join(component)),
                folder.as_str(),
            ),
            None => (dir.to_path_buf(), "messages"),
        };
        // Opened at the first message that can be read, so that a folder of
        // unreadable messages leaves no empty file behind.
        let mut output: Option<(BufWriter<File>, PathBuf)> = None;
        for (hash, received) in &source.messages {
            match archive.read_message(hash) {
                Ok(raw) => {
                    if output.is_none() {
                        make_directory(&directory)?;
                        let (file, path) =
                            UniqueNames::default().create(&directory, stem, "mbox")?;
                        report.files += 1;
                        output = Some((BufWriter::new(file), path));
                    }
                    if let Some((writer, path)) = &mut output {
                        write_mbox_message(writer, &raw, *received).map_err(io_error(path))?;
                    }
                    report.exported += 1;
                }
                Err(error) => report.fail(hash, crate::error_chain(&error)),
            }
            done += 1;
            if done.is_multiple_of(EXPORT_PROGRESS_EVERY) {
                progress(ExportProgress { done, total });
            }
        }
        if let Some((mut writer, path)) = output {
            writer.flush().map_err(io_error(&path))?;
        }
    }
    progress(ExportProgress { done: total, total });
    Ok(report)
}

fn write_mbox_message(
    output: &mut impl Write,
    raw: &[u8],
    received: Option<i64>,
) -> io::Result<()> {
    let envelope = envelope(raw);
    let sender = envelope
        .sender
        .as_deref()
        // The line is split at spaces; an address with one would be misread.
        .filter(|address| {
            !address.is_empty()
                && address
                    .chars()
                    .all(|character| character.is_ascii_graphic())
        })
        .unwrap_or("MAILER-DAEMON");
    let at = envelope
        .date
        .map(|date| date.to_timestamp())
        .or(received)
        .unwrap_or(0);
    writeln!(output, "From {sender} {}", asctime(at))?;
    for line in raw.split_inclusive(|byte| *byte == b'\n') {
        if is_from_line(line) {
            output.write_all(b">")?;
        }
        output.write_all(line)?;
    }
    if !raw.ends_with(b"\n") {
        output.write_all(b"\n")?;
    }
    output.write_all(b"\n")
}

/// A time the way C's `asctime` writes it, in UTC: `Mon Jan  5 10:00:00 2026`.
fn asctime(unix_seconds: i64) -> String {
    // The format has four digits for the year.
    let date = DateTime::from_timestamp(unix_seconds.clamp(0, 253_402_300_799));
    format!(
        "{} {} {:>2} {:02}:{:02}:{:02} {:04}",
        WEEKDAYS[usize::from(date.day_of_week()) % 7],
        MONTHS[usize::from(date.month.clamp(1, 12)) - 1],
        date.day,
        date.hour,
        date.minute,
        date.second,
        date.year
    )
}

/// Hands out file names that are not taken yet in a directory.
#[derive(Default)]
struct UniqueNames {
    /// The next number to try for a stem that was already found taken, so
    /// that a thousand messages with one subject do not each start at 2.
    next: HashMap<String, u32>,
}

impl UniqueNames {
    /// Creates `stem.extension` in `directory`, or `stem (2).extension` and
    /// so on if that exists. The file system decides what exists, so nothing
    /// is ever overwritten, whatever it thinks of letter case.
    fn create(
        &mut self,
        directory: &Path,
        stem: &str,
        extension: &str,
    ) -> Result<(File, PathBuf), TransferError> {
        let next = self.next.entry(stem.to_lowercase()).or_insert(1);
        loop {
            let name = match *next {
                1 => format!("{stem}.{extension}"),
                number => format!("{stem} ({number}).{extension}"),
            };
            *next += 1;
            let path = directory.join(name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((file, path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(io_error(&path)(error)),
            }
        }
    }
}

/// The file name of an exported message, without the extension:
/// `2026-01-05 1000 Ponuda za servis`.
fn file_stem(envelope: &Envelope, received: Option<i64>, hash: &ContentHash) -> String {
    let date = envelope
        .date
        .or_else(|| received.map(DateTime::from_timestamp))
        .map(|date| {
            format!(
                "{:04}-{:02}-{:02} {:02}{:02}",
                date.year, date.month, date.day, date.hour, date.minute
            )
        });
    let subject = envelope
        .subject
        .as_deref()
        .map(|subject| safe_name(subject, MAX_SUBJECT_CHARS))
        .filter(|subject| !subject.is_empty());
    match (date, subject) {
        (Some(date), Some(subject)) => format!("{date} {subject}"),
        (Some(date), None) => date,
        (None, Some(subject)) => subject,
        // Nothing to call it by but itself.
        (None, None) => hash.to_string()[..16].to_owned(),
    }
}

/// A folder or account name as a directory name.
fn safe_component(name: &str) -> String {
    let safe = safe_name(name, MAX_COMPONENT_CHARS);
    if safe.is_empty() {
        "_".to_owned()
    } else {
        safe
    }
}

/// Makes text usable as a file name on Windows, which is the strictest of
/// the systems this runs on: no characters it forbids, no dot or space at the
/// end, none of its device names, and not too long. The result may be empty.
///
/// Subjects and folder names are untrusted: this is also what keeps `..` and
/// path separators in them from leading a file out of the export directory.
fn safe_name(text: &str, max_chars: usize) -> String {
    let replaced: String = text
        .chars()
        .map(|character| match character {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            character if character.is_whitespace() => ' ',
            character if character.is_control() => '_',
            character => character,
        })
        .collect();
    let single_spaced = replaced.split(' ').filter(|word| !word.is_empty());
    let joined = single_spaced.collect::<Vec<_>>().join(" ");
    let cut: String = joined.chars().take(max_chars).collect();
    let mut name = cut.trim_end_matches(['.', ' ']).to_owned();
    // `CON`, and `CON.txt` just the same, are devices and not files.
    let device = name.split('.').next().unwrap_or_default().trim_end();
    let reserved = matches!(
        device.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
    ) || {
        let upper = device.to_ascii_uppercase();
        let numbered = upper.strip_prefix("COM").or(upper.strip_prefix("LPT"));
        numbered.is_some_and(|rest| matches!(rest.as_bytes(), [b'1'..=b'9']))
    };
    if reserved {
        name.insert(0, '_');
    }
    name
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::archive::{AuthKind, NewAccount, Security};
    use crate::search::Query;

    /// Monday 5 January 2026, 10:00 UTC.
    const JAN_5: i64 = 1_767_607_200;

    fn mail(subject: &str, body: &str) -> Vec<u8> {
        format!(
            "From: Ivan Horvat <ivan@example.com>\r\nTo: ana@example.com\r\n\
             Subject: {subject}\r\nDate: Mon, 5 Jan 2026 11:00:00 +0100\r\n\
             Message-ID: <{subject}@example.com>\r\n\r\n{body}\r\n"
        )
        .into_bytes()
    }

    fn no_progress() -> impl FnMut(ImportProgress) {
        |_| {}
    }

    fn write(path: &Path, content: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// An archive with one local account.
    fn local_archive(dir: &Path) -> (Archive, i64) {
        let mut archive = Archive::create(dir).unwrap();
        let account = archive.add_local_account("Uvezeno", 100).unwrap();
        (archive, account)
    }

    /// The hashes in each folder of an account, by the folder's shown name.
    fn contents(archive: &Archive, account: i64) -> Vec<(String, Vec<ContentHash>)> {
        let mut folders: Vec<_> = archive
            .folders(account)
            .unwrap()
            .into_iter()
            .map(|folder| {
                let mut hashes: Vec<_> = archive
                    .locations(folder.id)
                    .unwrap()
                    .into_iter()
                    .map(|location| location.hash)
                    .collect();
                hashes.sort();
                (imap::display_name(&folder.path), hashes)
            })
            .collect();
        folders.sort();
        folders
    }

    /// Every file below `dir`, as paths relative to it with `/` between
    /// levels, sorted.
    fn files_below(dir: &Path) -> Vec<String> {
        fn walk(dir: &Path, prefix: &str, found: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
                if entry.file_type().unwrap().is_dir() {
                    walk(&entry.path(), &format!("{name}/"), found);
                } else {
                    found.push(name);
                }
            }
        }
        let mut found = Vec::new();
        walk(dir, "", &mut found);
        found.sort();
        found
    }

    /// An archive with an IMAP account whose folders hold what a sync would
    /// have left there: a nested folder with a name outside ASCII, a message
    /// gone from the server, awkward subjects and line endings.
    fn synced_archive(dir: &Path) -> (Archive, i64) {
        let mut archive = Archive::create(dir).unwrap();
        let account = archive
            .add_account(
                NewAccount {
                    name: "Ured: glavni".into(),
                    host: "mail.example.com".into(),
                    port: 993,
                    username: "ured@example.com".into(),
                    security: Security::Tls,
                    auth: AuthKind::Password,
                },
                100,
            )
            .unwrap();
        let inbox = archive
            .see_folder(account, "INBOX", Some("/"), None)
            .unwrap();
        let paid = archive
            .see_folder(account, &mutf7::encode("Računi/Plaćeno"), Some("/"), None)
            .unwrap();
        archive
            .see_folder(account, "Prazno", Some("/"), None)
            .unwrap();

        let mut batch = Batch::new();
        let mut uid = 0;
        let mut seen = |batch: &mut Batch, folder_id: i64, raw: Vec<u8>| {
            uid += 1;
            let hash = batch.add_message(raw);
            batch.push(Event::LocationSeen {
                folder_id,
                uidvalidity: 7,
                uid,
                hash,
                flags: vec!["\\Seen".to_owned()],
                internal_date: Some(JAN_5 + i64::from(uid)),
                at: 200,
            });
        };
        for folder_id in [inbox, paid] {
            batch.push(Event::UidValiditySet {
                folder_id,
                uidvalidity: 7,
                at: 100,
            });
        }
        seen(&mut batch, inbox, mail("Ponuda", "Dobar dan."));
        seen(&mut batch, inbox, mail("Ponuda", "Jo\u{161} jednom."));
        seen(
            &mut batch,
            inbox,
            mail(
                "Citat",
                "Pismo:\r\n\r\nFrom here on it is a quote.\r\n>From there too.\r\n>>From everywhere.",
            ),
        );
        // No Date header, no subject, bytes that are not UTF-8.
        seen(
            &mut batch,
            inbox,
            b"From: ana@example.com\r\n\r\nPo\x9atovani,\r\n\r\n".to_vec(),
        );
        seen(
            &mut batch,
            paid,
            mail("Ra\u{10d}un 1/2026: pla\u{107}eno?", "Hvala."),
        );
        // The same message in a second folder.
        seen(&mut batch, paid, mail("Ponuda", "Dobar dan."));
        batch.push(Event::LocationGone {
            folder_id: inbox,
            uidvalidity: 7,
            uid: 1,
            at: 300,
        });
        archive.commit(batch).unwrap();
        (archive, account)
    }

    #[test]
    fn a_directory_of_eml_files_becomes_folders_of_a_local_account() {
        let dir = tempfile::tempdir().unwrap();
        let mail_dir = dir.path().join("Stara po\u{161}ta");
        let first = mail("Prva", "Tekst prve poruke.");
        let second = mail("Druga", "Tekst druge poruke.");
        let undated = b"Subject: Bez datuma\r\n\r\nTekst.\r\n".to_vec();
        write(&mail_dir.join("b.eml"), &second);
        write(&mail_dir.join("a.EML"), &first);
        write(&mail_dir.join("bilje\u{161}ke.txt"), b"not mail");
        write(&mail_dir.join("prazna.eml"), b"");
        write(&mail_dir.join("Ra\u{10d}uni/2024/c.eml"), &undated);
        write(&mail_dir.join("Ra\u{10d}uni/popis.pdf"), b"%PDF");
        fs::create_dir_all(mail_dir.join("Prazan direktorij")).unwrap();
        File::options()
            .write(true)
            .open(mail_dir.join("Ra\u{10d}uni/2024/c.eml"))
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000))
            .unwrap();

        let (mut archive, account) = local_archive(&dir.path().join("arhiva"));
        let mut seen_progress = Vec::new();
        let report = import_eml_dir(&mut archive, account, &mail_dir, &mut |progress| {
            seen_progress.push(progress);
        })
        .unwrap();

        assert_eq!(report.imported, 3);
        assert_eq!(report.already_there, 0);
        assert_eq!(report.folders, 2);
        assert_eq!(report.failed_count, 1);
        assert_eq!(
            report.failed,
            vec![(mail_dir.join("prazna.eml"), "the file is empty".to_owned())]
        );
        assert_eq!(
            seen_progress.first(),
            Some(&ImportProgress {
                stage: ImportStage::Reading,
                done: 0,
                total: 4
            })
        );
        assert!(seen_progress.contains(&ImportProgress {
            stage: ImportStage::Reading,
            done: 4,
            total: 4
        }));

        let folders = archive.folders(account).unwrap();
        let names: Vec<_> = folders.iter().map(|folder| folder.path.as_str()).collect();
        assert_eq!(names, ["Ra&AQ0-uni/2024", "Stara po&AWE-ta"]);
        for folder in &folders {
            assert!(folder.selected && folder.decided);
            assert_eq!(folder.uidvalidity, Some(1));
            assert_eq!(folder.delimiter.as_deref(), Some("/"));
        }

        // Files go in by name, whatever the case of the extension.
        let root = archive.locations(folders[1].id).unwrap();
        assert_eq!(root.len(), 2);
        assert_eq!((root[0].uid, root[0].hash), (1, ContentHash::of(&first)));
        assert_eq!((root[1].uid, root[1].hash), (2, ContentHash::of(&second)));
        assert_eq!(root[0].flags, ["\\Seen"]);
        assert_eq!(root[0].internal_date, Some(JAN_5));
        assert_eq!(root[0].gone_at, None);
        // Without a Date header, the file's own date has to do.
        let nested = archive.locations(folders[0].id).unwrap();
        assert_eq!(nested[0].internal_date, Some(1_500_000_000));

        assert_eq!(archive.read_message(&root[0].hash).unwrap(), first);
        assert_eq!(archive.unindexed().unwrap(), 0);
        let found = archive.count(&Query::parse("druge").unwrap()).unwrap();
        assert_eq!(found, 1);
    }

    #[test]
    fn importing_the_same_directory_twice_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mail_dir = dir.path().join("mail");
        write(&mail_dir.join("a.eml"), &mail("Prva", "Tekst."));
        write(&mail_dir.join("Posao/b.eml"), &mail("Druga", "Tekst."));
        // The same message twice in one folder is one message.
        write(&mail_dir.join("Posao/kopija.eml"), &mail("Druga", "Tekst."));
        let (mut archive, account) = local_archive(&dir.path().join("arhiva"));

        let first = import_eml_dir(&mut archive, account, &mail_dir, &mut no_progress()).unwrap();
        assert_eq!((first.imported, first.already_there), (2, 1));
        let before = contents(&archive, account);
        let records = archive.stats().unwrap();

        let second = import_eml_dir(&mut archive, account, &mail_dir, &mut no_progress()).unwrap();
        assert_eq!((second.imported, second.already_there), (0, 3));
        assert_eq!(contents(&archive, account), before);
        assert_eq!(archive.stats().unwrap(), records);

        // A file added since then is all the third import brings.
        write(
            &mail_dir.join("Posao/c.eml"),
            &mail("Tre\u{107}a", "Tekst."),
        );
        let third = import_eml_dir(&mut archive, account, &mail_dir, &mut no_progress()).unwrap();
        assert_eq!((third.imported, third.already_there), (1, 3));
        let work = archive
            .folders(account)
            .unwrap()
            .into_iter()
            .find(|folder| folder.path == "Posao")
            .unwrap();
        let uids: Vec<_> = archive
            .locations(work.id)
            .unwrap()
            .iter()
            .map(|location| location.uid)
            .collect();
        assert_eq!(uids, [1, 2]);
    }

    #[test]
    fn a_message_deleted_from_the_archive_is_not_imported_again() {
        let dir = tempfile::tempdir().unwrap();
        let mail_dir = dir.path().join("mail");
        let unwanted = mail("Neželjena", "Tekst.");
        write(&mail_dir.join("a.eml"), &unwanted);
        write(&mail_dir.join("b.eml"), &mail("Dobra", "Tekst."));
        let (mut archive, account) = local_archive(&dir.path().join("arhiva"));
        import_eml_dir(&mut archive, account, &mail_dir, &mut no_progress()).unwrap();
        let hash = ContentHash::of(&unwanted);
        archive.delete_message(&hash, 500).unwrap();

        let again = import_eml_dir(&mut archive, account, &mail_dir, &mut no_progress()).unwrap();
        assert_eq!(
            (again.imported, again.already_there, again.skipped_deleted),
            (0, 1, 1)
        );
        assert!(!archive.has_message(&hash).unwrap());

        // Nor does it get a place in a folder it has never been in.
        let mbox = dir.path().join("druga.mbox");
        let mut content = b"From ivan@example.com Mon Jan  5 10:00:00 2026\n".to_vec();
        content.extend_from_slice(&unwanted);
        let elsewhere = import_mbox(
            &mut archive,
            account,
            &mbox_file(&mbox, &content),
            "Druga",
            &mut no_progress(),
        )
        .unwrap();
        assert_eq!((elsewhere.imported, elsewhere.skipped_deleted), (0, 1));
        assert_eq!(archive.message_places(&hash).unwrap().len(), 1);
    }

    fn mbox_file(path: &Path, content: &[u8]) -> PathBuf {
        write(path, content);
        path.to_path_buf()
    }

    fn mbox_messages(content: &[u8]) -> Vec<Vec<u8>> {
        let mut reader = MboxReader::new(Cursor::new(content)).unwrap().unwrap();
        let mut messages = Vec::new();
        while let Some(message) = reader.next_message().unwrap() {
            messages.push(message.raw);
        }
        assert_eq!(reader.bytes_read, content.len() as u64);
        messages
    }

    #[test]
    fn an_mbox_is_split_at_from_lines_and_its_quoting_is_undone() {
        let content = b"\nFrom ivan@example.com Mon Jan  5 10:00:00 2026\n\
            Subject: prva\n\
            \n\
            Tekst.\n\
            From the start of a line, but not after an empty one.\n\
            \n\
            >From a quoted line.\n\
            >>From a line that was quoted before it was quoted.\n\
            > From nothing: this is an ordinary quotation.\n\
            \n\
            From ana@example.com Tue Jan  6 09:30:00 2026\r\n\
            Subject: druga\r\n\
            \r\n\
            Tekst.\r\n\
            \r\n\
            \r\n\
            From - Wed Jan  7 00:00:00 2026\n\
            Subject: bez kraja\n\
            \n\
            Tekst";
        assert_eq!(
            mbox_messages(content),
            [
                b"Subject: prva\n\nTekst.\n\
                  From the start of a line, but not after an empty one.\n\n\
                  From a quoted line.\n\
                  >From a line that was quoted before it was quoted.\n\
                  > From nothing: this is an ordinary quotation.\n"
                    .to_vec(),
                // Only the last empty line is the format's.
                b"Subject: druga\r\n\r\nTekst.\r\n\r\n".to_vec(),
                b"Subject: bez kraja\n\nTekst".to_vec(),
            ]
        );
        assert!(mbox_messages(b"").is_empty());
        assert!(
            MboxReader::new(Cursor::new(b"Subject: x\n\n"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn an_mbox_file_becomes_one_folder_and_importing_it_twice_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let first = mail("Prva", "Tekst.");
        let mut content = b"From ivan@example.com Mon Jan  5 10:00:00 2026\n".to_vec();
        content.extend_from_slice(&first);
        content.extend_from_slice(b"\nFrom - Tue Jan  6 09:30:00 2026\n");
        content.extend_from_slice(b"Subject: Bez datuma\n\nTekst.\n\n");
        content.extend_from_slice(b"From - Tue Jan  6 09:30:00 2026\n\n");
        let file = mbox_file(&dir.path().join("stara.mbox"), &content);
        let (mut archive, account) = local_archive(&dir.path().join("arhiva"));

        let mut last = None;
        let report = import_mbox(
            &mut archive,
            account,
            &file,
            "Stara/Ra\u{10d}uni",
            &mut |progress| {
                if progress.stage == ImportStage::Reading {
                    last = Some(progress);
                }
            },
        )
        .unwrap();
        assert_eq!((report.imported, report.folders), (2, 1));
        assert_eq!(
            report.failed,
            vec![(file.clone(), "message 3 is empty".to_owned())]
        );
        let size = content.len() as u64;
        assert_eq!(
            last.map(|progress| (progress.done, progress.total)),
            Some((size, size))
        );

        let folders = archive.folders(account).unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(imap::display_name(&folders[0].path), "Stara/Ra\u{10d}uni");
        let locations = archive.locations(folders[0].id).unwrap();
        assert_eq!(locations[0].hash, ContentHash::of(&first));
        assert_eq!(locations[0].internal_date, Some(JAN_5));
        // No Date header: the `From ` line knows.
        assert_eq!(locations[1].internal_date, Some(JAN_5 + 86_400 - 1_800));
        assert_eq!(archive.unindexed().unwrap(), 0);

        let again = import_mbox(
            &mut archive,
            account,
            &file,
            "Stara/Ra\u{10d}uni",
            &mut no_progress(),
        )
        .unwrap();
        assert_eq!((again.imported, again.already_there), (0, 2));
        assert_eq!(archive.locations(folders[0].id).unwrap(), locations);
    }

    #[test]
    fn a_file_that_is_not_an_mbox_and_an_imap_account_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, account) = synced_archive(&dir.path().join("arhiva"));
        let file = mbox_file(
            &dir.path().join("a.mbox"),
            b"From a@example.com\nSubject: x\n\n",
        );
        assert!(matches!(
            import_mbox(&mut archive, account, &file, "X", &mut no_progress()),
            Err(TransferError::NotLocal(name)) if name == "Ured: glavni"
        ));
        assert!(matches!(
            import_eml_dir(&mut archive, account, dir.path(), &mut no_progress()),
            Err(TransferError::NotLocal(_))
        ));
        assert!(matches!(
            import_eml_dir(&mut archive, 99, dir.path(), &mut no_progress()),
            Err(TransferError::Archive(ArchiveError::UnknownAccount(99)))
        ));

        let local = archive.add_local_account("Uvezeno", 100).unwrap();
        let picture = mbox_file(&dir.path().join("slika.png"), b"\x89PNG\r\n\x1a\n");
        assert!(matches!(
            import_mbox(&mut archive, local, &picture, "X", &mut no_progress()),
            Err(TransferError::NotMbox(_))
        ));
        assert!(matches!(
            import_eml_dir(
                &mut archive,
                local,
                &dir.path().join("nema"),
                &mut no_progress()
            ),
            Err(TransferError::Io { .. })
        ));
        assert!(archive.folders(local).unwrap().is_empty());
    }

    #[test]
    fn names_are_made_safe_for_windows() {
        assert_eq!(
            safe_name("Re: ponuda <hitno> a/b\\c|d?e*f\"g", 100),
            "Re_ ponuda _hitno_ a_b_c_d_e_f_g"
        );
        assert_eq!(
            safe_name("  vi\u{161}e\t razmaka\r\n i redova ", 100),
            "vi\u{161}e razmaka i redova"
        );
        assert_eq!(
            safe_name("kraj s to\u{10d}kama. . .", 100),
            "kraj s to\u{10d}kama"
        );
        assert_eq!(safe_name("zvono\u{7}", 100), "zvono_");
        assert_eq!(safe_name("..", 100), "");
        assert_eq!(safe_name("con", 100), "_con");
        assert_eq!(safe_name("NUL.txt", 100), "_NUL.txt");
        assert_eq!(safe_name("LPT1 ", 100), "_LPT1");
        assert_eq!(safe_name("COM0", 100), "COM0");
        assert_eq!(safe_name("console", 100), "console");
        assert_eq!(safe_name(&"\u{161}".repeat(300), 100).chars().count(), 100);
        // Cutting must not leave a space or a dot at the end either.
        assert_eq!(safe_name("abc. def", 5), "abc");
        assert_eq!(safe_component("../.."), ".._");
        assert_eq!(safe_component(".."), "_");
        assert_eq!(safe_component("."), "_");

        let hash = ContentHash::of(b"x");
        let dated = envelope(&mail("Ponuda: nova", "Tekst."));
        // The sender's clock, as on the message.
        assert_eq!(
            file_stem(&dated, Some(0), &hash),
            "2026-01-05 1100 Ponuda_ nova"
        );
        let bare = envelope(b"X-Nothing: here\r\n\r\n");
        assert_eq!(file_stem(&bare, Some(JAN_5), &hash), "2026-01-05 1000");
        assert_eq!(file_stem(&bare, None, &hash), hash.to_string()[..16]);
        assert_eq!(asctime(JAN_5), "Mon Jan  5 10:00:00 2026");
        assert_eq!(
            separator_date(b"From - Mon Jan  5 10:00:00 2026\r\n"),
            Some(JAN_5)
        );
        assert_eq!(
            separator_date(b"From a@b.c Mon Jan 05 10:00:00 +0000 2026\n"),
            Some(JAN_5)
        );
        assert_eq!(separator_date(b"From a@b.c\n"), None);
    }

    #[test]
    fn exported_eml_files_are_named_apart_and_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, _) = synced_archive(&dir.path().join("arhiva"));
        let out = dir.path().join("izvoz");

        let mut seen_progress = Vec::new();
        let report = export_eml(&archive, &ExportScope::All, &out, &mut |progress| {
            seen_progress.push(progress);
        })
        .unwrap();
        assert_eq!(
            (report.exported, report.files, report.failed_count),
            (6, 6, 0)
        );
        assert_eq!(
            seen_progress.last(),
            Some(&ExportProgress { done: 6, total: 6 })
        );
        // The folder without mail leaves no directory; the message gone from
        // the server is exported like the rest.
        assert_eq!(
            files_below(&out),
            [
                "Ured_ glavni/INBOX/2026-01-05 1000.eml",
                "Ured_ glavni/INBOX/2026-01-05 1100 Citat.eml",
                "Ured_ glavni/INBOX/2026-01-05 1100 Ponuda (2).eml",
                "Ured_ glavni/INBOX/2026-01-05 1100 Ponuda.eml",
                "Ured_ glavni/Ra\u{10d}uni/Pla\u{107}eno/2026-01-05 1100 Ponuda.eml",
                "Ured_ glavni/Ra\u{10d}uni/Pla\u{107}eno/2026-01-05 1100 Ra\u{10d}un 1_2026_ pla\u{107}eno_.eml",
            ]
        );
        let first = out.join("Ured_ glavni/INBOX/2026-01-05 1100 Ponuda.eml");
        assert_eq!(fs::read(&first).unwrap(), mail("Ponuda", "Dobar dan."));

        // A second export into the same place keeps what is there.
        fs::write(&first, b"mine").unwrap();
        let scope = ExportScope::Messages(vec![
            ContentHash::of(&mail("Ponuda", "Dobar dan.")),
            ContentHash::of(&mail("Ponuda", "Dobar dan.")),
            ContentHash::of(b"not in the archive"),
        ]);
        let inbox = out.join("Ured_ glavni/INBOX");
        let again = export_eml(&archive, &scope, &inbox, &mut |_| {}).unwrap();
        assert_eq!((again.exported, again.files, again.failed_count), (1, 1, 1));
        assert_eq!(
            again.failed[0].0,
            ContentHash::of(b"not in the archive").to_string()
        );
        assert_eq!(fs::read(&first).unwrap(), b"mine");
        assert_eq!(
            fs::read(inbox.join("2026-01-05 1100 Ponuda (3).eml")).unwrap(),
            mail("Ponuda", "Dobar dan.")
        );
    }

    #[test]
    fn an_export_can_be_limited_to_an_account_or_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, account) = synced_archive(&dir.path().join("arhiva"));
        // A second account of the same name gets a directory of its own.
        let local = archive.add_local_account("ured: GLAVNI", 100).unwrap();
        let mail_dir = dir.path().join("mail");
        write(&mail_dir.join("a.eml"), &mail("Uvezena", "Tekst."));
        import_eml_dir(&mut archive, local, &mail_dir, &mut no_progress()).unwrap();

        let out = dir.path().join("sve");
        export_mbox(&archive, &ExportScope::All, &out, &mut |_| {}).unwrap();
        assert_eq!(
            files_below(&out),
            [
                "Ured_ glavni/INBOX.mbox",
                "Ured_ glavni/Ra\u{10d}uni/Pla\u{107}eno.mbox",
                "ured_ GLAVNI (2)/mail.mbox",
            ]
        );

        let out = dir.path().join("racun");
        let report =
            export_mbox(&archive, &ExportScope::Account(local), &out, &mut |_| {}).unwrap();
        assert_eq!((report.exported, report.files), (1, 1));
        assert_eq!(files_below(&out), ["ured_ GLAVNI (2)/mail.mbox"]);

        let paid = archive.folders(account).unwrap()[2].id;
        let out = dir.path().join("mapa");
        let report = export_eml(&archive, &ExportScope::Folder(paid), &out, &mut |_| {}).unwrap();
        assert_eq!(report.exported, 2);
        assert_eq!(files_below(&out).len(), 2);
        // Twice into the same place: a second file next to the first.
        export_mbox(&archive, &ExportScope::Folder(paid), &out, &mut |_| {}).unwrap();
        export_mbox(&archive, &ExportScope::Folder(paid), &out, &mut |_| {}).unwrap();
        assert!(
            out.join("Ured_ glavni/Ra\u{10d}uni/Pla\u{107}eno (2).mbox")
                .is_file()
        );

        assert!(matches!(
            export_eml(&archive, &ExportScope::Folder(999), &out, &mut |_| {}),
            Err(TransferError::UnknownFolder(999))
        ));
        assert!(matches!(
            export_eml(&archive, &ExportScope::Account(999), &out, &mut |_| {}),
            Err(TransferError::Archive(ArchiveError::UnknownAccount(999)))
        ));
    }

    /// What `synced_archive` holds, as an import of its export should show it.
    fn expected_contents(archive: &Archive, account: i64) -> Vec<(String, Vec<ContentHash>)> {
        let mut expected = contents(archive, account);
        expected.retain(|(_, hashes)| !hashes.is_empty());
        expected
    }

    #[test]
    fn eml_files_exported_and_imported_again_are_the_same_messages_in_the_same_folders() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, account) = synced_archive(&dir.path().join("arhiva"));
        let out = dir.path().join("izvoz");
        export_eml(&archive, &ExportScope::All, &out, &mut |_| {}).unwrap();

        let (mut copy, local) = local_archive(&dir.path().join("kopija"));
        let report = import_eml_dir(
            &mut copy,
            local,
            &out.join("Ured_ glavni"),
            &mut no_progress(),
        )
        .unwrap();
        assert_eq!((report.imported, report.failed_count), (6, 0));
        assert_eq!(contents(&copy, local), expected_contents(&archive, account));
    }

    #[test]
    fn an_mbox_exported_and_imported_again_is_the_same_messages() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, account) = synced_archive(&dir.path().join("arhiva"));
        let out = dir.path().join("izvoz");
        let report = export_mbox(&archive, &ExportScope::All, &out, &mut |_| {}).unwrap();
        assert_eq!((report.exported, report.files), (6, 2));

        // Lines that look like the start of a message are quoted in the file.
        let inbox = fs::read(out.join("Ured_ glavni/INBOX.mbox")).unwrap();
        let text = String::from_utf8_lossy(&inbox);
        assert!(text.starts_with("From ivan@example.com Mon Jan  5 10:00:00 2026\n"));
        assert!(text.contains("\r\n>From here on it is a quote.\r\n"));
        assert!(text.contains("\r\n>>From there too.\r\n"));
        assert!(text.contains("\r\n>>>From everywhere.\r\n"));
        // No Date header: the sender, and the date the server received it.
        assert!(text.contains("\nFrom ana@example.com Mon Jan  5 10:00:04 2026\n"));

        let (mut copy, local) = local_archive(&dir.path().join("kopija"));
        for (file, folder) in [
            ("Ured_ glavni/INBOX.mbox", "INBOX"),
            (
                "Ured_ glavni/Ra\u{10d}uni/Pla\u{107}eno.mbox",
                "Ra\u{10d}uni/Pla\u{107}eno",
            ),
        ] {
            import_mbox(
                &mut copy,
                local,
                &out.join(file),
                folder,
                &mut no_progress(),
            )
            .unwrap();
        }
        assert_eq!(contents(&copy, local), expected_contents(&archive, account));
        let inbox = &copy.folders(local).unwrap()[0];
        let undated = &copy.locations(inbox.id).unwrap()[3];
        assert_eq!(undated.internal_date, Some(JAN_5 + 4));
    }

    #[test]
    fn a_message_without_a_final_line_break_gains_one_in_an_mbox() {
        let mut written = Vec::new();
        write_mbox_message(&mut written, b"Subject: x\r\n\r\nFrom nowhere", None).unwrap();
        assert_eq!(
            written,
            b"From MAILER-DAEMON Thu Jan  1 00:00:00 1970\nSubject: x\r\n\r\n>From nowhere\n\n"
        );
        assert_eq!(
            mbox_messages(&written),
            [b"Subject: x\r\n\r\nFrom nowhere\n".to_vec()]
        );
    }

    #[test]
    fn many_messages_are_committed_in_batches_with_progress_between() {
        let dir = tempfile::tempdir().unwrap();
        let mail_dir = dir.path().join("mail");
        let count = BATCH_MESSAGES as u64 * 2 + 50;
        for number in 0..count {
            write(
                &mail_dir.join(format!("{number:04}.eml")),
                &mail(&format!("Poruka {number}"), "Tekst."),
            );
        }
        let (mut archive, account) = local_archive(&dir.path().join("arhiva"));
        let mut reading = Vec::new();
        let report = import_eml_dir(&mut archive, account, &mail_dir, &mut |progress| {
            if progress.stage == ImportStage::Reading {
                reading.push(progress.done);
            }
        })
        .unwrap();
        assert_eq!(report.imported, count);
        assert_eq!(reading, [0, 200, 400, count]);
        let folder = &archive.folders(account).unwrap()[0];
        assert_eq!(u64::from(folder.last_uid), count);
        assert_eq!(archive.locations(folder.id).unwrap().len() as u64, count);
    }
}
