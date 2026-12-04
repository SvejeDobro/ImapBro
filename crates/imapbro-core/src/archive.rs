//! An archive directory: pack files plus the database derived from them.
//!
//! Every change goes through [`Archive::commit`]. New messages are appended to
//! the packs as message records and everything else as a journal record of
//! [`Event`]s; only then is the same change applied to SQLite. The database
//! remembers how far into the packs it has got, so opening an archive replays
//! whatever the database has not seen: nothing after a clean shutdown, the
//! last batch after a crash, everything when the database file is missing.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::pack::{
    CompactReport, FIRST_RECORD_OFFSET, PackError, PackOptions, PackStore, RecordInfo, RecordKind,
    RecordLocation, RewrittenPack,
};
use crate::{ContentHash, PACKS_DIR};

const DB_FILE: &str = "archive.db";
const LOCK_FILE: &str = "archive.lock";
const JOURNAL_VERSION: u32 = 1;

/// Schema migrations, applied in order. `PRAGMA user_version` is the number of
/// migrations already applied. Never edit an entry that has shipped; add one.
const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE replay_state (
        id        INTEGER PRIMARY KEY CHECK (id = 1),
        pack_id   INTEGER NOT NULL,
        offset    INTEGER NOT NULL
    );
    INSERT INTO replay_state VALUES (1, 0, 0);

    CREATE TABLE accounts (
        id         INTEGER PRIMARY KEY,
        name       TEXT NOT NULL,
        host       TEXT NOT NULL,
        port       INTEGER NOT NULL,
        username   TEXT NOT NULL,
        security   TEXT NOT NULL,
        auth       TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );

    CREATE TABLE folders (
        id          INTEGER PRIMARY KEY,
        account_id  INTEGER NOT NULL REFERENCES accounts(id),
        path        TEXT NOT NULL,
        delimiter   TEXT,
        special_use TEXT,
        selected    INTEGER NOT NULL DEFAULT 0,
        uidvalidity INTEGER,
        last_uid    INTEGER NOT NULL DEFAULT 0,
        UNIQUE (account_id, path)
    );

    -- No foreign key from locations to messages: a location whose message
    -- record was lost to disk damage is still worth knowing about.
    CREATE TABLE messages (
        hash        BLOB PRIMARY KEY,
        pack_id     INTEGER NOT NULL,
        pack_offset INTEGER NOT NULL,
        size        INTEGER NOT NULL
    ) WITHOUT ROWID;

    CREATE TABLE locations (
        folder_id     INTEGER NOT NULL REFERENCES folders(id),
        uidvalidity   INTEGER NOT NULL,
        uid           INTEGER NOT NULL,
        message_hash  BLOB NOT NULL,
        flags         TEXT NOT NULL,
        internal_date INTEGER,
        first_seen_at INTEGER NOT NULL,
        gone_at       INTEGER,
        PRIMARY KEY (folder_id, uidvalidity, uid)
    ) WITHOUT ROWID;

    CREATE INDEX locations_by_message ON locations (message_hash);
",
    "
    -- What restore has put where: one row per message per destination folder.
    CREATE TABLE restores (
        account_id   INTEGER NOT NULL REFERENCES accounts(id),
        folder       TEXT NOT NULL,
        uidvalidity  INTEGER NOT NULL,
        message_hash BLOB NOT NULL,
        uid          INTEGER,
        restored_at  INTEGER NOT NULL,
        PRIMARY KEY (account_id, folder, uidvalidity, message_hash)
    ) WITHOUT ROWID;
",
    "
    -- What the indexer read out of each message; see the search module.
    -- Filled by indexing, not by replaying the journal.
    CREATE TABLE message_meta (
        id           INTEGER PRIMARY KEY,
        hash         BLOB NOT NULL UNIQUE,
        message_id   TEXT,
        date         INTEGER,
        from_name    TEXT,
        from_address TEXT,
        subject      TEXT,
        attachments  INTEGER NOT NULL,
        indexer      INTEGER NOT NULL
    );
    CREATE INDEX message_meta_by_date ON message_meta (date);
    CREATE INDEX message_meta_by_message_id ON message_meta (message_id);

    -- Full-text index; its rowid is message_meta.id.
    CREATE VIRTUAL TABLE message_text USING fts5(
        subject, sender, recipients, attachments, body,
        content = '', contentless_delete = 1,
        tokenize = 'unicode61 remove_diacritics 2'
    );
",
    "
    -- SHA-256 of a server certificate the user chose to trust for the account.
    ALTER TABLE accounts ADD COLUMN certificate_pin BLOB;
",
    "
    -- Whether the user has said yes or no to archiving the folder. A folder
    -- that shows up on the server is not archived until someone decides.
    ALTER TABLE folders ADD COLUMN decided INTEGER NOT NULL DEFAULT 0;
    UPDATE folders SET decided = selected;
",
    "
    -- Messages the user deleted from the archive. They stay deleted: a sync
    -- that meets the same message again does not store it anew.
    CREATE TABLE deleted_messages (
        hash       BLOB PRIMARY KEY,
        deleted_at INTEGER NOT NULL
    ) WITHOUT ROWID;
",
    "
    -- Work that leaves the database untrustworthy if it is cut short. A row
    -- here when the archive is opened means: rebuild the database.
    CREATE TABLE maintenance (
        task TEXT PRIMARY KEY
    ) WITHOUT ROWID;
",
    "
    -- How each sync of each account ended, for the user to look back on.
    CREATE TABLE sync_runs (
        account_id     INTEGER NOT NULL,
        started_at     INTEGER NOT NULL,
        finished_at    INTEGER NOT NULL,
        fetched        INTEGER NOT NULL,
        flags_changed  INTEGER NOT NULL,
        gone           INTEGER NOT NULL,
        failed_folders INTEGER NOT NULL,
        cancelled      INTEGER NOT NULL,
        error          TEXT,
        PRIMARY KEY (account_id, started_at)
    ) WITHOUT ROWID;
",
    "
    -- Messages that left the archive with the only account that had them.
    -- Unlike a deleted message, one of these is archived again if a sync
    -- meets it again; until then its bytes are for compaction to erase.
    CREATE TABLE unreferenced_messages (
        hash BLOB PRIMARY KEY
    ) WITHOUT ROWID;
",
    "
    -- When a sync found that the folder is no longer on the server. The
    -- folder and what was archived from it stay.
    ALTER TABLE folders ADD COLUMN gone_at INTEGER;

    -- The log of syncs had one line per account and second, so a sync that
    -- began in the same second as another took its line. Every sync has a
    -- line of its own now, in the order they ended.
    CREATE TABLE sync_log (
        id             INTEGER PRIMARY KEY,
        account_id     INTEGER NOT NULL,
        started_at     INTEGER NOT NULL,
        finished_at    INTEGER NOT NULL,
        fetched        INTEGER NOT NULL,
        flags_changed  INTEGER NOT NULL,
        gone           INTEGER NOT NULL,
        failed_folders INTEGER NOT NULL,
        cancelled      INTEGER NOT NULL,
        error          TEXT
    );
    INSERT INTO sync_log (account_id, started_at, finished_at, fetched, flags_changed, gone,
                          failed_folders, cancelled, error)
        SELECT account_id, started_at, finished_at, fetched, flags_changed, gone,
               failed_folders, cancelled, error
        FROM sync_runs ORDER BY finished_at, started_at, account_id;
    DROP TABLE sync_runs;
",
    "
    ALTER TABLE accounts ADD COLUMN mailcow TEXT;
",
];

pub type Result<T> = std::result::Result<T, ArchiveError>;

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error(transparent)]
    Pack(#[from] PackError),
    #[error("database error")]
    Db(#[from] rusqlite::Error),
    #[error("I/O error on {}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} is not an ImapBro archive", .0.display())]
    NotAnArchive(PathBuf),
    #[error("{} is not empty; an archive needs a directory of its own", .0.display())]
    NotEmpty(PathBuf),
    #[error("the archive is in use by another ImapBro process")]
    Locked,
    #[error("the archive is open for reading only")]
    ReadOnly,
    #[error("the archive has to be opened for writing once before it can be read")]
    NeedsWriter,
    #[error("the database is ahead of the pack files; rebuild it from the packs")]
    DatabaseAhead,
    #[error("the archive was written by a newer version of ImapBro (schema {0})")]
    NewerSchema(i64),
    #[error("journal record at pack {pack_id}, offset {offset} cannot be decoded")]
    Journal {
        pack_id: u32,
        offset: u64,
        #[source]
        source: serde_json::Error,
    },
    #[error("journal record at pack {pack_id}, offset {offset} has unsupported version {version}")]
    JournalVersion {
        pack_id: u32,
        offset: u64,
        version: u32,
    },
    #[error("message {0} is not in the archive")]
    UnknownMessage(ContentHash),
    #[error("account {0} is not in the archive")]
    UnknownAccount(i64),
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> ArchiveError + '_ {
    move |source| ArchiveError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Current time as Unix seconds, the unit of every timestamp in the archive.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// How the connection to the IMAP server is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    /// TLS from the first byte (usually port 993).
    Tls,
    /// Plain connection upgraded with STARTTLS (usually port 143).
    StartTls,
    /// No encryption. Only on the user's explicit request.
    Plain,
}

impl Security {
    fn as_str(self) -> &'static str {
        match self {
            Self::Tls => "tls",
            Self::StartTls => "start_tls",
            Self::Plain => "plain",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "tls" => Some(Self::Tls),
            "start_tls" => Some(Self::StartTls),
            "plain" => Some(Self::Plain),
            _ => None,
        }
    }
}

/// How the account authenticates. Secrets are never stored in the archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    Password,
    OAuth2,
    /// No server at all: the account holds mail imported from files. See
    /// [`Archive::add_local_account`].
    Local,
}

impl AuthKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::OAuth2 => "oauth2",
            Self::Local => "local",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "password" => Some(Self::Password),
            "oauth2" => Some(Self::OAuth2),
            "local" => Some(Self::Local),
            _ => None,
        }
    }
}

/// One change to the archive's state, as written to the journal.
///
/// Events carry every value they need, including ids and timestamps, so that
/// replaying the journal always produces the same database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    AccountAdded {
        id: i64,
        name: String,
        host: String,
        port: u16,
        username: String,
        security: Security,
        auth: AuthKind,
        at: i64,
    },
    /// A folder exists on the server. Repeating it updates the folder.
    FolderSeen {
        id: i64,
        account_id: i64,
        path: String,
        delimiter: Option<String>,
        special_use: Option<String>,
    },
    /// The user chose whether the folder is archived. Until this happens for
    /// a folder, it is neither archived nor considered decided.
    FolderSelected { id: i64, selected: bool },
    /// The folder's UIDVALIDITY was learned or has changed. UIDs seen under
    /// any other UIDVALIDITY no longer exist on the server.
    UidValiditySet {
        folder_id: i64,
        uidvalidity: u32,
        at: i64,
    },
    /// A message was found in a folder.
    LocationSeen {
        folder_id: i64,
        uidvalidity: u32,
        uid: u32,
        hash: ContentHash,
        flags: Vec<String>,
        internal_date: Option<i64>,
        at: i64,
    },
    FlagsChanged {
        folder_id: i64,
        uidvalidity: u32,
        uid: u32,
        flags: Vec<String>,
    },
    /// The message is no longer in the folder on the server. It stays archived.
    LocationGone {
        folder_id: i64,
        uidvalidity: u32,
        uid: u32,
        at: i64,
    },
    /// The user deleted a message from the archive. It can no longer be
    /// listed, found, read or restored, and is not archived again if a sync
    /// meets it again. Its bytes stay in the pack file they were written to.
    MessageDeleted { hash: ContentHash, at: i64 },
    /// The user trusted, or stopped trusting, a server certificate that the
    /// operating system does not vouch for.
    CertificatePinned {
        account_id: i64,
        sha256: Option<ContentHash>,
    },
    /// Restore appended a message to a folder of an account. `uid` is the UID
    /// the server gave it, when the server tells.
    Restored {
        account_id: i64,
        folder: String,
        uidvalidity: u32,
        uid: Option<u32>,
        hash: ContentHash,
        at: i64,
    },
    /// The user changed how an account is named or reached. The mailbox
    /// itself, the user name, stays what it was.
    AccountChanged {
        id: i64,
        name: String,
        host: String,
        port: u16,
        security: Security,
    },
    /// The user removed an account. Its folders, what was seen in them and
    /// its logs go, and so do the messages that were nowhere else.
    AccountRemoved { id: i64 },
    /// The account was added with the API key of a mailcow server, which
    /// made its password; `server` is that server's name.
    AccountFromMailcow { account_id: i64, server: String },
    /// A sync of an account ended, well or badly. Kept as a log; nothing
    /// else depends on it.
    SyncFinished {
        account_id: i64,
        started_at: i64,
        finished_at: i64,
        fetched: u64,
        flags_changed: u64,
        gone: u64,
        failed_folders: u64,
        cancelled: bool,
        error: Option<String>,
    },
    /// A sync found that the folder is no longer on the server: deleted
    /// there, or renamed, which looks the same. Every message in it is gone
    /// from the server with it, and stays archived. A later `FolderSeen`
    /// means the server has a folder of that name again.
    FolderGone { folder_id: i64, at: i64 },
}

#[derive(Serialize)]
struct JournalOut<'a> {
    v: u32,
    events: &'a [Event],
}

#[derive(Deserialize)]
struct JournalVersionOnly {
    v: u32,
}

#[derive(Deserialize)]
struct JournalIn {
    events: Vec<Event>,
}

/// Messages and events that are committed together.
#[derive(Debug, Default)]
pub struct Batch {
    messages: Vec<(ContentHash, Vec<u8>)>,
    events: Vec<Event>,
}

impl Batch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds raw RFC 822 bytes and returns their hash. A message the archive
    /// already holds is not stored again.
    pub fn add_message(&mut self, raw: Vec<u8>) -> ContentHash {
        let hash = ContentHash::of(&raw);
        self.messages.push((hash, raw));
        hash
    }

    pub fn push(&mut self, event: Event) {
        self.events.push(event);
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty() && self.events.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAccount {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub security: Security,
    pub auth: AuthKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub security: Security,
    pub auth: AuthKind,
    pub created_at: i64,
    /// SHA-256 of a server certificate to accept even though the operating
    /// system does not trust it.
    pub certificate_pin: Option<ContentHash>,
    /// The mailcow server whose API key added the account and made its
    /// password, if one did.
    pub mailcow: Option<String>,
}

impl Account {
    /// Whether the account holds imported mail and has no server. Such an
    /// account is never synced and cannot be restored into.
    pub fn is_local(&self) -> bool {
        self.auth == AuthKind::Local
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: i64,
    pub account_id: i64,
    /// The folder name exactly as the server sends it (modified UTF-7); see
    /// [`crate::imap::display_name`].
    pub path: String,
    pub delimiter: Option<String>,
    pub special_use: Option<String>,
    /// Whether the folder is archived.
    pub selected: bool,
    /// Whether the user has decided about archiving the folder. A folder
    /// found on the server stays unarchived and undecided until they do.
    pub decided: bool,
    pub uidvalidity: Option<u32>,
    /// Highest UID archived under the current UIDVALIDITY.
    pub last_uid: u32,
    /// When a sync found the folder missing from the server; `None` while
    /// the server has it. What was archived from it stays either way.
    pub gone_at: Option<i64>,
}

/// One place a message is or was: a UID in a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub folder_id: i64,
    pub uidvalidity: u32,
    pub uid: u32,
    pub hash: ContentHash,
    pub flags: Vec<String>,
    pub internal_date: Option<i64>,
    pub first_seen_at: i64,
    /// When the message was found missing on the server, if it was.
    pub gone_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub accounts: u64,
    pub folders: u64,
    /// Distinct messages stored.
    pub messages: u64,
    /// Total size of the stored messages, uncompressed.
    pub message_bytes: u64,
    /// Places messages are or were, across all folders.
    pub locations: u64,
    /// Locations still present on the server at the last sync.
    pub live_locations: u64,
}

/// One sync of one account, as it ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncRun {
    pub account_id: i64,
    pub started_at: i64,
    pub finished_at: i64,
    /// Messages newly archived.
    pub fetched: u64,
    pub flags_changed: u64,
    /// Messages found to be gone from the server.
    pub gone: u64,
    /// Folders that could not be synced.
    pub failed_folders: u64,
    /// The user stopped it before it was through.
    pub cancelled: bool,
    /// Why the account could not be synced at all.
    pub error: Option<String>,
}

/// A folder a message is or was in, and when the archive first saw it there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePlace {
    pub account_id: i64,
    pub account_name: String,
    /// The folder name as stored; see [`crate::imap::display_name`].
    pub folder_path: String,
    /// When the message was archived from this folder.
    pub first_seen_at: i64,
    /// When it was found missing there, if it was.
    pub gone_at: Option<i64>,
}

/// Which of a folder's messages a restore brings back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The messages that were in the folder at the last sync.
    Current,
    /// The messages that were in the folder at this time (Unix seconds).
    At(i64),
    /// Every message ever archived from the folder, deleted ones included.
    Everything,
}

/// A message to restore, with the flags and date it had in its folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreItem {
    pub hash: ContentHash,
    pub flags: Vec<String>,
    pub internal_date: Option<i64>,
    pub size: u64,
}

/// What opening the archive had to replay from the packs.
#[derive(Debug, Default)]
pub struct ReplayReport {
    /// Pack records applied to the database.
    pub records: u64,
    /// Records that could not be applied. The database lacks their content.
    pub problems: Vec<ArchiveError>,
}

pub struct Archive {
    dir: PathBuf,
    pub(crate) packs: PackStore,
    pub(crate) db: Connection,
    replay: ReplayReport,
    /// A commit put records into the packs and failed before the database
    /// had them: the database is behind the packs, as after a crash, and
    /// must catch up before anything else is committed.
    behind: bool,
    // Held for the lifetime of a writable archive; the OS releases it on
    // close. A read-only archive holds none.
    _lock: Option<File>,
}

impl Archive {
    /// Creates a new archive in `dir`, which must be empty or not exist yet.
    pub fn create(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        fs::create_dir_all(dir).map_err(io_error(dir))?;
        if fs::read_dir(dir).map_err(io_error(dir))?.next().is_some() {
            return Err(ArchiveError::NotEmpty(dir.to_path_buf()));
        }
        let packs_dir = dir.join(PACKS_DIR);
        fs::create_dir(&packs_dir).map_err(io_error(&packs_dir))?;
        Self::open_with(dir, PackOptions::default(), false)
    }

    /// Opens an existing archive for reading and writing.
    ///
    /// Brings the database up to date with the packs first; see
    /// [`Self::replay_report`]. Fails with [`ArchiveError::Locked`] if another
    /// process has the archive open.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(dir.as_ref(), PackOptions::default(), false)
    }

    /// Throws the database away and rebuilds it from the packs.
    pub fn rebuild(dir: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(dir.as_ref(), PackOptions::default(), true)
    }

    fn open_with(dir: &Path, options: PackOptions, discard_db: bool) -> Result<Self> {
        let packs_dir = dir.join(PACKS_DIR);
        if !packs_dir.is_dir() {
            return Err(ArchiveError::NotAnArchive(dir.to_path_buf()));
        }
        let lock = acquire_lock(dir)?;
        let db_path = dir.join(DB_FILE);
        if discard_db {
            remove_db_files(dir)?;
        }
        let packs = PackStore::open(&packs_dir, options)?;
        let mut db = open_db(&db_path)?;
        // A compaction that did not finish moved records without telling the
        // database where to. The packs are whole either way, so start over.
        let unfinished: bool =
            db.query_row("SELECT EXISTS (SELECT 1 FROM maintenance)", [], |row| {
                row.get(0)
            })?;
        if unfinished {
            drop(db);
            remove_db_files(dir)?;
            db = open_db(&db_path)?;
        }
        let mut archive = Self {
            dir: dir.to_path_buf(),
            packs,
            db,
            replay: ReplayReport::default(),
            behind: false,
            _lock: Some(lock),
        };
        // A database that cannot grow, for tests of a full disk.
        #[cfg(feature = "test-hooks")]
        if let Some(pages) = std::env::var("IMAPBRO_TEST_DB_PAGES")
            .ok()
            .and_then(|pages| pages.parse::<i64>().ok())
        {
            let now: i64 = archive
                .db
                .query_row("PRAGMA page_count", [], |row| row.get(0))?;
            let _: i64 = archive.db.query_row(
                &format!("PRAGMA max_page_count = {}", now + pages),
                [],
                |row| row.get(0),
            )?;
        }
        archive.replay = archive.replay_packs()?;
        Ok(archive)
    }

    /// Whether something has the archive in `dir` open for writing right
    /// now. Only a moment's truth: by the time it is acted on it may have
    /// changed, so it is for choosing not to try, never for assuming that
    /// a try will work.
    pub fn in_use(dir: impl AsRef<Path>) -> bool {
        matches!(acquire_lock(dir.as_ref()), Err(ArchiveError::Locked))
    }

    /// Opens an existing archive for reading only.
    ///
    /// This takes no lock, so it works while another process or thread has the
    /// archive open for writing, and sees what that writer commits. Nothing is
    /// repaired or brought up to date here: an archive that needs that must be
    /// opened for writing once first ([`ArchiveError::NeedsWriter`]).
    pub fn open_read_only(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        let packs_dir = dir.join(PACKS_DIR);
        let db_path = dir.join(DB_FILE);
        if !packs_dir.is_dir() {
            return Err(ArchiveError::NotAnArchive(dir.to_path_buf()));
        }
        if !db_path.is_file() {
            return Err(ArchiveError::NeedsWriter);
        }
        let db = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let applied: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if applied > MIGRATIONS.len() as i64 {
            return Err(ArchiveError::NewerSchema(applied));
        }
        if applied < MIGRATIONS.len() as i64 {
            return Err(ArchiveError::NeedsWriter);
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            packs: PackStore::open_read_only(&packs_dir)?,
            db,
            replay: ReplayReport::default(),
            behind: false,
            _lock: None,
        })
    }

    /// Whether this archive was opened with [`Self::open_read_only`].
    pub fn is_read_only(&self) -> bool {
        self._lock.is_none()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What opening this archive replayed from the packs.
    pub fn replay_report(&self) -> &ReplayReport {
        &self.replay
    }

    /// The pack store behind the archive, for inspection.
    pub fn packs(&self) -> &PackStore {
        &self.packs
    }

    /// Applies records the database has not seen yet.
    fn replay_packs(&mut self) -> Result<ReplayReport> {
        let (seen_pack, seen_offset): (u32, u64) = self.db.query_row(
            "SELECT pack_id, offset FROM replay_state WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as u64)),
        )?;
        if seen_pack > 0 {
            match self.packs.pack_len(seen_pack)? {
                Some(len) if seen_offset <= len => {}
                _ => return Err(ArchiveError::DatabaseAhead),
            }
        }

        let mut report = ReplayReport::default();
        for pack_id in self.packs.pack_ids()? {
            if pack_id < seen_pack {
                continue;
            }
            let start = if pack_id == seen_pack {
                seen_offset
            } else {
                FIRST_RECORD_OFFSET
            };
            let scan = match self.packs.scan_from(pack_id, start) {
                Ok(scan) => scan,
                Err(error) => {
                    report.problems.push(error.into());
                    continue;
                }
            };

            let mut tx = self.db.transaction()?;
            let mut position = start;
            for item in scan {
                let info = match item {
                    Ok(info) => info,
                    Err(error) => {
                        // The scan cannot go past a damaged record header.
                        report.problems.push(error.into());
                        break;
                    }
                };
                position = info.end_offset();
                match info.kind {
                    RecordKind::Message => insert_message(&tx, &info)?,
                    RecordKind::Journal => {
                        let events = match read_journal(&self.packs, &info) {
                            Ok(events) => events,
                            Err(error) => {
                                report.problems.push(error);
                                continue;
                            }
                        };
                        let savepoint = tx.savepoint()?;
                        match apply_all(&savepoint, &events) {
                            Ok(()) => savepoint.commit()?,
                            Err(error) if is_constraint_violation(&error) => {
                                // Dropping the savepoint undoes the partial batch.
                                report.problems.push(error.into());
                                continue;
                            }
                            Err(error) => return Err(error.into()),
                        }
                    }
                }
                report.records += 1;
            }
            set_replay_state(&tx, pack_id, position)?;
            tx.commit()?;
        }
        Ok(report)
    }

    /// Stores the batch's new messages and applies its events, durably.
    ///
    /// If an event cannot be applied (it refers to a folder that does not
    /// exist, say), none of the batch's events take effect and the error is
    /// returned; the batch's messages stay stored either way.
    pub fn commit(&mut self, batch: Batch) -> Result<()> {
        if self.is_read_only() {
            return Err(ArchiveError::ReadOnly);
        }
        // An earlier commit left records in the packs that the database
        // has not seen (the disk was full, say). Writing the place of this
        // commit over that would hide them from the database for good.
        if self.behind {
            self.replay_packs()?;
            self.behind = false;
        }
        // From the first record appended until the database has it, a
        // failure leaves the database behind.
        self.behind = true;
        self.commit_inner(batch)
    }

    fn commit_inner(&mut self, batch: Batch) -> Result<()> {
        let mut stored = Vec::new();
        let mut in_batch = HashSet::new();
        for (hash, raw) in &batch.messages {
            if in_batch.insert(*hash) && !self.has_message(hash)? && !self.is_deleted(hash)? {
                stored.push(self.packs.append(RecordKind::Message, raw)?);
            }
        }

        let mut tx = self.db.transaction()?;
        for info in &stored {
            insert_message(&tx, info)?;
        }
        let mut last = stored.last().copied();

        // Try the events on the database before they go into the journal, so
        // that a batch the database rejects never becomes part of the packs.
        let mut rejected = None;
        if !batch.events.is_empty() {
            let savepoint = tx.savepoint()?;
            match apply_all(&savepoint, &batch.events) {
                Ok(()) => {
                    let journal = serde_json::to_vec(&JournalOut {
                        v: JOURNAL_VERSION,
                        events: &batch.events,
                    })
                    .expect("events serialize to JSON");
                    last = Some(self.packs.append(RecordKind::Journal, &journal)?);
                    savepoint.commit()?;
                }
                Err(error) => rejected = Some(error),
            }
        }

        if let Some(last) = last {
            self.packs.sync()?;
            set_replay_state(&tx, last.location.pack_id, last.end_offset())?;
            tx.commit()?;
        } else {
            drop(tx);
        }
        // The database has all that went into the packs.
        self.behind = false;
        match rejected {
            Some(error) => Err(error.into()),
            None => Ok(()),
        }
    }

    pub fn has_message(&self, hash: &ContentHash) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE hash = ?1)",
            [hash.as_bytes().as_slice()],
            |row| row.get(0),
        )?)
    }

    /// Whether the user deleted this message from the archive.
    pub fn is_deleted(&self, hash: &ContentHash) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM deleted_messages WHERE hash = ?1)",
            [hash.as_bytes().as_slice()],
            |row| row.get(0),
        )?)
    }

    /// Deletes a message from the archive for good: it disappears from every
    /// folder, from search and from restores, and stays away even if a later
    /// sync finds it on the server again.
    ///
    /// The message's bytes are not erased from the pack file; nothing in the
    /// archive reads them any more.
    pub fn delete_message(&mut self, hash: &ContentHash, at: i64) -> Result<()> {
        if !self.has_message(hash)? {
            return Err(ArchiveError::UnknownMessage(*hash));
        }
        let mut batch = Batch::new();
        batch.push(Event::MessageDeleted { hash: *hash, at });
        self.commit(batch)
    }

    /// Erases deleted messages from the pack files and gives their space
    /// back. Until this runs, a deleted message is out of reach of the archive
    /// but its bytes are still in a pack.
    ///
    /// Only the packs that hold a deleted message are rewritten. If this is
    /// cut short, the next opening of the archive rebuilds the database.
    pub fn compact(&mut self) -> Result<CompactReport> {
        if self.is_read_only() {
            return Err(ArchiveError::ReadOnly);
        }
        let dead: HashSet<ContentHash> = {
            // Deleted messages, and those that went with a removed account
            // and have not been archived again since.
            let mut statement = self.db.prepare(
                "SELECT hash FROM deleted_messages
                 UNION
                 SELECT u.hash FROM unreferenced_messages u
                 WHERE NOT EXISTS (SELECT 1 FROM messages m WHERE m.hash = u.hash)",
            )?;
            let rows = statement.query_map([], |row| Ok(ContentHash::from_bytes(row.get(0)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if dead.is_empty() {
            return Ok(CompactReport::default());
        }
        self.db.execute(
            "INSERT OR IGNORE INTO maintenance (task) VALUES ('compacting')",
            [],
        )?;

        let Self { packs, db, .. } = self;
        let mut failure = None;
        let report = packs.compact(
            &|record| record.kind == RecordKind::Message && dead.contains(&record.hash),
            &mut |pack| match record_new_places(db, pack) {
                Ok(()) => true,
                Err(error) => {
                    failure = Some(error);
                    false
                }
            },
        )?;
        if let Some(error) = failure {
            // The marker stays: the database is rebuilt at the next opening.
            return Err(error.into());
        }
        self.db.execute("DELETE FROM maintenance", [])?;
        Ok(report)
    }

    /// Returns a message's raw RFC 822 bytes, checked against its hash.
    pub fn read_message(&self, hash: &ContentHash) -> Result<Vec<u8>> {
        let location = self
            .db
            .query_row(
                "SELECT pack_id, pack_offset FROM messages WHERE hash = ?1",
                [hash.as_bytes().as_slice()],
                |row| {
                    Ok(RecordLocation {
                        pack_id: row.get(0)?,
                        offset: row.get::<_, i64>(1)? as u64,
                    })
                },
            )
            .optional()?
            .ok_or(ArchiveError::UnknownMessage(*hash))?;
        Ok(self.packs.read(location)?.data)
    }

    /// Adds an account and returns its id.
    pub fn add_account(&mut self, account: NewAccount, at: i64) -> Result<i64> {
        let id = self.next_id("accounts")?;
        let mut batch = Batch::new();
        batch.push(Event::AccountAdded {
            id,
            name: account.name,
            host: account.host,
            port: account.port,
            username: account.username,
            security: account.security,
            auth: account.auth,
            at,
        });
        self.commit(batch)?;
        Ok(id)
    }

    /// Adds an account for mail that comes from files instead of a server
    /// (see the `transfer` module) and returns its id.
    ///
    /// It is an ordinary account with nothing to connect to: the host and the
    /// user name are empty and the port is 0. `security` has to say something;
    /// it says `Tls`, the one value that could not make a connection less
    /// safe if some code did try to use it.
    pub fn add_local_account(&mut self, name: &str, at: i64) -> Result<i64> {
        self.add_account(
            NewAccount {
                name: name.to_owned(),
                host: String::new(),
                port: 0,
                username: String::new(),
                security: Security::Tls,
                auth: AuthKind::Local,
            },
            at,
        )
    }

    fn require_account(&self, id: i64) -> Result<()> {
        let known: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM accounts WHERE id = ?1)",
            [id],
            |row| row.get(0),
        )?;
        if known {
            Ok(())
        } else {
            Err(ArchiveError::UnknownAccount(id))
        }
    }

    /// Changes how an account is named and how its server is reached. A
    /// local account has no server, so only its name changes.
    pub fn update_account(
        &mut self,
        id: i64,
        name: &str,
        host: &str,
        port: u16,
        security: Security,
    ) -> Result<()> {
        let known = self.accounts()?.into_iter().find(|known| known.id == id);
        let known = known.ok_or(ArchiveError::UnknownAccount(id))?;
        let (host, port, security) = if known.is_local() {
            (known.host.as_str(), known.port, known.security)
        } else {
            (host, port, security)
        };
        let mut batch = Batch::new();
        batch.push(Event::AccountChanged {
            id,
            name: name.to_owned(),
            host: host.to_owned(),
            port,
            security,
        });
        self.commit(batch)
    }

    /// How many messages are in the archive only because of this account:
    /// what [`Self::remove_account`] would take out of the archive.
    pub fn messages_only_in(&self, account_id: i64) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT COUNT(*) FROM messages m
             WHERE EXISTS (SELECT 1 FROM locations l JOIN folders f ON f.id = l.folder_id
                           WHERE l.message_hash = m.hash AND f.account_id = ?1)
               AND NOT EXISTS (SELECT 1 FROM locations l JOIN folders f ON f.id = l.folder_id
                               WHERE l.message_hash = m.hash AND f.account_id <> ?1)",
            [account_id],
            |row| row.get::<_, i64>(0),
        )? as u64)
    }

    /// Removes an account from the archive, with its folders and with the
    /// messages no other account has. Their bytes stay in the packs until
    /// [`Self::compact`] runs. Nothing changes on the server.
    pub fn remove_account(&mut self, id: i64) -> Result<()> {
        self.require_account(id)?;
        let mut batch = Batch::new();
        batch.push(Event::AccountRemoved { id });
        self.commit(batch)
    }

    /// Records that a folder exists on the server and returns its id, adding
    /// the folder if the archive does not know the path yet.
    pub fn see_folder(
        &mut self,
        account_id: i64,
        path: &str,
        delimiter: Option<&str>,
        special_use: Option<&str>,
    ) -> Result<i64> {
        let known = self
            .db
            .query_row(
                "SELECT id, delimiter, special_use, gone_at FROM folders
                 WHERE account_id = ?1 AND path = ?2",
                params![account_id, path],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                    ))
                },
            )
            .optional()?;
        let id = match known {
            // A folder that had left the server is said to be back.
            Some((id, known_delimiter, known_special_use, None))
                if known_delimiter.as_deref() == delimiter
                    && known_special_use.as_deref() == special_use =>
            {
                return Ok(id);
            }
            Some((id, ..)) => id,
            None => self.next_id("folders")?,
        };
        let mut batch = Batch::new();
        batch.push(Event::FolderSeen {
            id,
            account_id,
            path: path.to_owned(),
            delimiter: delimiter.map(str::to_owned),
            special_use: special_use.map(str::to_owned),
        });
        self.commit(batch)?;
        Ok(id)
    }

    /// Records that a folder is no longer on the server, and with it every
    /// message that was in it. Returns how many messages that was. Nothing
    /// leaves the archive.
    pub fn folder_left_server(&mut self, folder_id: i64, at: i64) -> Result<u64> {
        let live: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM locations WHERE folder_id = ?1 AND gone_at IS NULL",
            [folder_id],
            |row| row.get(0),
        )?;
        let mut batch = Batch::new();
        batch.push(Event::FolderGone { folder_id, at });
        self.commit(batch)?;
        Ok(live as u64)
    }

    /// Remembers that an account was added with the API key of the mailcow
    /// server `server`.
    pub fn mark_from_mailcow(&mut self, account_id: i64, server: &str) -> Result<()> {
        let mut batch = Batch::new();
        batch.push(Event::AccountFromMailcow {
            account_id,
            server: server.to_owned(),
        });
        self.commit(batch)
    }

    /// Remembers a server certificate to trust for an account, or with
    /// `None` forgets it.
    pub fn pin_certificate(&mut self, account_id: i64, sha256: Option<ContentHash>) -> Result<()> {
        let mut batch = Batch::new();
        batch.push(Event::CertificatePinned { account_id, sha256 });
        self.commit(batch)
    }

    /// Writes down how a sync of an account ended.
    pub fn record_sync(&mut self, run: &SyncRun) -> Result<()> {
        let mut batch = Batch::new();
        batch.push(Event::SyncFinished {
            account_id: run.account_id,
            started_at: run.started_at,
            finished_at: run.finished_at,
            fetched: run.fetched,
            flags_changed: run.flags_changed,
            gone: run.gone,
            failed_folders: run.failed_folders,
            cancelled: run.cancelled,
            error: run.error.clone(),
        });
        self.commit(batch)
    }

    /// The most recent syncs, newest first.
    pub fn sync_runs(&self, limit: u32) -> Result<Vec<SyncRun>> {
        let mut statement = self.db.prepare(
            "SELECT account_id, started_at, finished_at, fetched, flags_changed, gone,
                    failed_folders, cancelled, error
             FROM sync_log ORDER BY started_at DESC, id DESC LIMIT ?1",
        )?;
        let rows = statement.query_map([limit], |row| {
            Ok(SyncRun {
                account_id: row.get(0)?,
                started_at: row.get(1)?,
                finished_at: row.get(2)?,
                fetched: row.get::<_, i64>(3)? as u64,
                flags_changed: row.get::<_, i64>(4)? as u64,
                gone: row.get::<_, i64>(5)? as u64,
                failed_folders: row.get::<_, i64>(6)? as u64,
                cancelled: row.get(7)?,
                error: row.get(8)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// How much room the archive takes on the disk: packs and database.
    pub fn disk_bytes(&self) -> Result<u64> {
        let mut total = 0;
        for dir in [self.dir.clone(), self.dir.join(PACKS_DIR)] {
            for entry in fs::read_dir(&dir).map_err(io_error(&dir))? {
                let entry = entry.map_err(io_error(&dir))?;
                let about = entry.metadata().map_err(io_error(&entry.path()))?;
                if about.is_file() {
                    total += about.len();
                }
            }
        }
        Ok(total)
    }

    /// Copies the whole archive into `destination`, which must be empty or
    /// not exist yet. The archive must be open for writing, so that nothing
    /// changes it meanwhile. `progress` is told the bytes copied so far and
    /// the bytes there are. The copy is an archive of its own; nothing here
    /// touches the original.
    pub fn copy_to(&self, destination: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
        if self.is_read_only() {
            return Err(ArchiveError::ReadOnly);
        }
        fs::create_dir_all(destination).map_err(io_error(destination))?;
        let mut existing = fs::read_dir(destination).map_err(io_error(destination))?;
        if existing.next().is_some() {
            return Err(ArchiveError::NotEmpty(destination.to_path_buf()));
        }
        let total = self.disk_bytes()?;
        let mut copied = 0;
        progress(copied, total);
        let packs = self.dir.join(PACKS_DIR);
        let packs_copy = destination.join(PACKS_DIR);
        fs::create_dir(&packs_copy).map_err(io_error(&packs_copy))?;
        for entry in fs::read_dir(&packs).map_err(io_error(&packs))? {
            let entry = entry.map_err(io_error(&packs))?;
            let from = entry.path();
            if !from.is_file() {
                continue;
            }
            let to = packs_copy.join(entry.file_name());
            copied += fs::copy(&from, &to).map_err(io_error(&to))?;
            progress(copied.min(total), total);
        }
        // The database may have changes that are still in its write-ahead
        // log; this writes a whole, tidy copy of it whatever state it is in.
        let db_copy = destination.join(DB_FILE);
        let name = db_copy.to_str().ok_or_else(|| ArchiveError::Io {
            path: db_copy.clone(),
            source: io::Error::new(io::ErrorKind::InvalidInput, "path is not valid Unicode"),
        })?;
        self.db.execute("VACUUM INTO ?1", [name])?;
        progress(total, total);
        Ok(())
    }

    /// Removes the files of the archive in `dir` from the disk, and the
    /// directory itself if nothing else is in it. Fails with
    /// [`ArchiveError::Locked`] while anything has the archive open for
    /// writing.
    pub fn remove_files(dir: &Path) -> Result<()> {
        let packs = dir.join(PACKS_DIR);
        if !packs.is_dir() {
            return Err(ArchiveError::NotAnArchive(dir.to_path_buf()));
        }
        drop(acquire_lock(dir)?);
        for entry in fs::read_dir(&packs).map_err(io_error(&packs))? {
            let path = entry.map_err(io_error(&packs))?.path();
            if path.is_file() {
                fs::remove_file(&path).map_err(io_error(&path))?;
            }
        }
        remove_db_files(dir)?;
        let lock = dir.join(LOCK_FILE);
        fs::remove_file(&lock).map_err(io_error(&lock))?;
        // Whatever else the user keeps there is theirs; then the directory
        // stays.
        let _ = fs::remove_dir(&packs);
        let _ = fs::remove_dir(dir);
        Ok(())
    }

    /// Sets whether a folder is archived.
    pub fn select_folder(&mut self, folder_id: i64, selected: bool) -> Result<()> {
        let mut batch = Batch::new();
        batch.push(Event::FolderSelected {
            id: folder_id,
            selected,
        });
        self.commit(batch)
    }

    /// The messages of a folder that fall in `scope`, each once, oldest
    /// first. Messages whose content was lost to disk damage are left out.
    pub fn restorable(&self, folder_id: i64, scope: Scope) -> Result<Vec<RestoreItem>> {
        let mut seen = HashSet::new();
        let mut items = self.copies(folder_id, scope)?;
        // Of several copies the newest tells the flags; they are oldest
        // first, so the last of each is kept.
        items.reverse();
        items.retain(|item| seen.insert(item.hash));
        items.reverse();
        Ok(items)
    }

    /// The messages of a folder that fall in `scope`, oldest first, each as
    /// many times as the folder held it at once: a message the folder had
    /// twice is here twice. With `Scope::Everything`, a message that is no
    /// longer in the folder is here once, however many places it has been
    /// seen in over time, and not at all if the folder still has it.
    pub fn copies(&self, folder_id: i64, scope: Scope) -> Result<Vec<RestoreItem>> {
        let (condition, at) = match scope {
            Scope::Current => ("l.gone_at IS NULL AND ?2 = ?2", 0),
            Scope::At(at) => (
                "l.first_seen_at <= ?2 AND (l.gone_at IS NULL OR l.gone_at > ?2)",
                at,
            ),
            Scope::Everything => ("?2 = ?2", 0),
        };
        // What is in the folder comes first, then what has left it, the
        // newest place first: of the places a message has left, only the
        // newest counts, and none if the folder has the message.
        let mut statement = self.db.prepare(&format!(
            "SELECT l.message_hash, l.flags, l.internal_date, m.size, l.gone_at IS NULL
             FROM locations l JOIN messages m ON m.hash = l.message_hash
             WHERE l.folder_id = ?1 AND {condition}
             ORDER BY l.gone_at IS NULL DESC, l.uidvalidity DESC, l.uid DESC"
        ))?;
        let rows = statement.query_map(params![folder_id, at], |row| {
            let flags: String = row.get(1)?;
            let item = RestoreItem {
                hash: ContentHash::from_bytes(row.get(0)?),
                flags: flags.split_whitespace().map(str::to_owned).collect(),
                internal_date: row.get(2)?,
                size: row.get::<_, i64>(3)? as u64,
            };
            Ok((item, row.get::<_, bool>(4)?))
        })?;
        let everything = matches!(scope, Scope::Everything);
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for row in rows {
            let (item, in_folder) = row?;
            let first = seen.insert(item.hash);
            if first || (in_folder || !everything) {
                items.push(item);
            }
        }
        items.reverse();
        items.sort_by_key(|item| item.internal_date);
        Ok(items)
    }

    /// These messages as something to put on a server, each once, oldest
    /// first: with the flags and the date of the newest place the archive
    /// knows them in. Messages the archive does not hold are left out.
    pub fn items_of(&self, hashes: &[ContentHash]) -> Result<Vec<RestoreItem>> {
        let mut statement = self.db.prepare(
            "SELECT l.flags, l.internal_date, m.size
             FROM messages m LEFT JOIN locations l ON l.message_hash = m.hash
             WHERE m.hash = ?1
             ORDER BY l.first_seen_at DESC, l.uid DESC
             LIMIT 1",
        )?;
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for hash in hashes {
            if !seen.insert(*hash) {
                continue;
            }
            let found = statement
                .query_row(params![hash.as_bytes().as_slice()], |row| {
                    let flags: Option<String> = row.get(0)?;
                    Ok(RestoreItem {
                        hash: *hash,
                        flags: flags
                            .unwrap_or_default()
                            .split_whitespace()
                            .map(str::to_owned)
                            .collect(),
                        internal_date: row.get(1)?,
                        size: row.get::<_, i64>(2)? as u64,
                    })
                })
                .optional()?;
            items.extend(found);
        }
        items.sort_by_key(|item| item.internal_date);
        Ok(items)
    }

    /// Which message each UID of a folder held, for every UID the archive has
    /// ever seen under this UIDVALIDITY.
    pub fn hashes_by_uid(
        &self,
        folder_id: i64,
        uidvalidity: u32,
    ) -> Result<HashMap<u32, ContentHash>> {
        let mut statement = self.db.prepare(
            "SELECT uid, message_hash FROM locations
             WHERE folder_id = ?1 AND uidvalidity = ?2",
        )?;
        let rows = statement.query_map(params![folder_id, uidvalidity], |row| {
            Ok((row.get(0)?, ContentHash::from_bytes(row.get(1)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Which message restore put at each UID of a destination folder. Only
    /// restores whose UID the server reported are included.
    pub fn restored_by_uid(
        &self,
        account_id: i64,
        folder: &str,
        uidvalidity: u32,
    ) -> Result<HashMap<u32, ContentHash>> {
        let mut statement = self.db.prepare(
            "SELECT uid, message_hash FROM restores
             WHERE account_id = ?1 AND folder = ?2 AND uidvalidity = ?3 AND uid IS NOT NULL",
        )?;
        let rows = statement.query_map(params![account_id, folder, uidvalidity], |row| {
            Ok((row.get(0)?, ContentHash::from_bytes(row.get(1)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every folder the message is or was in, oldest sighting first.
    pub fn message_places(&self, hash: &ContentHash) -> Result<Vec<MessagePlace>> {
        let mut statement = self.db.prepare(
            "SELECT a.id, a.name, f.path, l.first_seen_at, l.gone_at
             FROM locations l
             JOIN folders f ON f.id = l.folder_id
             JOIN accounts a ON a.id = f.account_id
             WHERE l.message_hash = ?1
             ORDER BY l.first_seen_at, a.id, f.path",
        )?;
        let rows = statement.query_map([hash.as_bytes().as_slice()], |row| {
            Ok(MessagePlace {
                account_id: row.get(0)?,
                account_name: row.get(1)?,
                folder_path: row.get(2)?,
                first_seen_at: row.get(3)?,
                gone_at: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Flags by UID of the messages that were in the folder at the last sync.
    pub fn live_locations(
        &self,
        folder_id: i64,
        uidvalidity: u32,
    ) -> Result<HashMap<u32, Vec<String>>> {
        let mut statement = self.db.prepare(
            "SELECT uid, flags FROM locations
             WHERE folder_id = ?1 AND uidvalidity = ?2 AND gone_at IS NULL",
        )?;
        let rows = statement.query_map(params![folder_id, uidvalidity], |row| {
            let flags: String = row.get(1)?;
            Ok((
                row.get(0)?,
                flags.split_whitespace().map(str::to_owned).collect(),
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn next_id(&self, table: &'static str) -> Result<i64> {
        Ok(self.db.query_row(
            &format!("SELECT COALESCE(MAX(id), 0) + 1 FROM {table}"),
            [],
            |row| row.get(0),
        )?)
    }

    pub fn accounts(&self) -> Result<Vec<Account>> {
        let mut statement = self.db.prepare(
            "SELECT id, name, host, port, username, security, auth, created_at,
                    certificate_pin, mailcow
             FROM accounts ORDER BY id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(Account {
                id: row.get(0)?,
                name: row.get(1)?,
                host: row.get(2)?,
                port: row.get(3)?,
                username: row.get(4)?,
                security: parse_column(row, 5, Security::parse)?,
                auth: parse_column(row, 6, AuthKind::parse)?,
                created_at: row.get(7)?,
                certificate_pin: row
                    .get::<_, Option<[u8; 32]>>(8)?
                    .map(ContentHash::from_bytes),
                mailcow: row.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn folders(&self, account_id: i64) -> Result<Vec<Folder>> {
        let mut statement = self.db.prepare(
            "SELECT id, account_id, path, delimiter, special_use, selected, uidvalidity, last_uid,
                    decided, gone_at
             FROM folders WHERE account_id = ?1 ORDER BY path",
        )?;
        let rows = statement.query_map([account_id], |row| {
            Ok(Folder {
                id: row.get(0)?,
                account_id: row.get(1)?,
                path: row.get(2)?,
                delimiter: row.get(3)?,
                special_use: row.get(4)?,
                selected: row.get(5)?,
                uidvalidity: row.get(6)?,
                last_uid: row.get(7)?,
                decided: row.get(8)?,
                gone_at: row.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every location recorded for a folder, including ones gone from the
    /// server and ones from an earlier UIDVALIDITY.
    pub fn locations(&self, folder_id: i64) -> Result<Vec<Location>> {
        let mut statement = self.db.prepare(
            "SELECT folder_id, uidvalidity, uid, message_hash, flags, internal_date,
                    first_seen_at, gone_at
             FROM locations WHERE folder_id = ?1 ORDER BY uidvalidity, uid",
        )?;
        let rows = statement.query_map([folder_id], |row| {
            let flags: String = row.get(4)?;
            Ok(Location {
                folder_id: row.get(0)?,
                uidvalidity: row.get(1)?,
                uid: row.get(2)?,
                hash: ContentHash::from_bytes(row.get(3)?),
                flags: flags.split_whitespace().map(str::to_owned).collect(),
                internal_date: row.get(5)?,
                first_seen_at: row.get(6)?,
                gone_at: row.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A number that changes whenever another connection has changed the
    /// database: another process, or a writer in this one. Something that
    /// shows the archive compares it with the last it saw to know that
    /// there is news.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .db
            .query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }

    pub fn stats(&self) -> Result<Stats> {
        Ok(self.db.query_row(
            "SELECT (SELECT COUNT(*) FROM accounts),
                    (SELECT COUNT(*) FROM folders),
                    (SELECT COUNT(*) FROM messages),
                    (SELECT COALESCE(SUM(size), 0) FROM messages),
                    (SELECT COUNT(*) FROM locations),
                    (SELECT COUNT(*) FROM locations WHERE gone_at IS NULL)",
            [],
            |row| {
                Ok(Stats {
                    accounts: row.get::<_, i64>(0)? as u64,
                    folders: row.get::<_, i64>(1)? as u64,
                    messages: row.get::<_, i64>(2)? as u64,
                    message_bytes: row.get::<_, i64>(3)? as u64,
                    locations: row.get::<_, i64>(4)? as u64,
                    live_locations: row.get::<_, i64>(5)? as u64,
                })
            },
        )?)
    }
}

fn remove_db_files(dir: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let path = dir.join(format!("{DB_FILE}{suffix}"));
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(io_error(&path)(source)),
        }
    }
    Ok(())
}

fn acquire_lock(dir: &Path) -> Result<File> {
    let path = dir.join(LOCK_FILE);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(io_error(&path))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(ArchiveError::Locked),
        Err(TryLockError::Error(source)) => Err(io_error(&path)(source)),
    }
}

fn open_db(path: &Path) -> Result<Connection> {
    let mut db = Connection::open(path)?;
    // The database can always be replayed from the packs, so it does not need
    // to survive power loss on its own; WAL with NORMAL keeps it consistent.
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;",
    )?;

    let applied: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if applied > MIGRATIONS.len() as i64 {
        return Err(ArchiveError::NewerSchema(applied));
    }
    for (index, migration) in MIGRATIONS.iter().enumerate().skip(applied as usize) {
        let tx = db.transaction()?;
        tx.execute_batch(migration)?;
        tx.pragma_update(None, "user_version", index as i64 + 1)?;
        tx.commit()?;
    }
    Ok(db)
}

fn is_constraint_violation(error: &rusqlite::Error) -> bool {
    error.sqlite_error_code() == Some(ErrorCode::ConstraintViolation)
}

fn parse_column<T>(
    row: &rusqlite::Row<'_>,
    index: usize,
    parse: fn(&str) -> Option<T>,
) -> rusqlite::Result<T> {
    let text: String = row.get(index)?;
    parse(&text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            format!("unexpected value {text:?}").into(),
        )
    })
}

/// Tells the database where a rewritten pack's records are now.
fn record_new_places(db: &mut Connection, pack: &RewrittenPack) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    for (old, new_offset) in &pack.moved {
        if old.kind == RecordKind::Message {
            tx.execute(
                "UPDATE messages SET pack_offset = ?4
                 WHERE hash = ?1 AND pack_id = ?2 AND pack_offset = ?3",
                params![
                    old.hash.as_bytes().as_slice(),
                    pack.pack_id,
                    old.location.offset as i64,
                    *new_offset as i64
                ],
            )?;
        }
    }
    // If this is the pack the database had read up to, it has still read all
    // of it; only the end has moved.
    tx.execute(
        "UPDATE replay_state SET offset = ?2 WHERE id = 1 AND pack_id = ?1",
        params![pack.pack_id, pack.new_len as i64],
    )?;
    tx.commit()
}

fn set_replay_state(db: &Connection, pack_id: u32, offset: u64) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE replay_state SET pack_id = ?1, offset = ?2 WHERE id = 1",
        params![pack_id, offset as i64],
    )?;
    Ok(())
}

fn insert_message(db: &Connection, info: &RecordInfo) -> rusqlite::Result<()> {
    // The same message can be stored twice if a crash hid the first copy from
    // the database for a while; the first copy stays the one in use.
    db.execute(
        "INSERT OR IGNORE INTO messages (hash, pack_id, pack_offset, size)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            info.hash.as_bytes().as_slice(),
            info.location.pack_id,
            info.location.offset as i64,
            info.raw_len as i64
        ],
    )?;
    Ok(())
}

fn read_journal(packs: &PackStore, info: &RecordInfo) -> Result<Vec<Event>> {
    let record = packs.read(info.location)?;
    let undecodable = |source| ArchiveError::Journal {
        pack_id: info.location.pack_id,
        offset: info.location.offset,
        source,
    };
    let version: JournalVersionOnly = serde_json::from_slice(&record.data).map_err(undecodable)?;
    if version.v != JOURNAL_VERSION {
        return Err(ArchiveError::JournalVersion {
            pack_id: info.location.pack_id,
            offset: info.location.offset,
            version: version.v,
        });
    }
    let journal: JournalIn = serde_json::from_slice(&record.data).map_err(undecodable)?;
    Ok(journal.events)
}

fn apply_all(db: &Connection, events: &[Event]) -> rusqlite::Result<()> {
    events.iter().try_for_each(|event| apply(db, event))
}

/// Applies one event to the database. This is the only code that changes the
/// account, folder and location tables, for live commits and replay alike.
fn apply(db: &Connection, event: &Event) -> rusqlite::Result<()> {
    match event {
        Event::AccountAdded {
            id,
            name,
            host,
            port,
            username,
            security,
            auth,
            at,
        } => {
            db.execute(
                "INSERT INTO accounts (id, name, host, port, username, security, auth, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    name,
                    host,
                    port,
                    username,
                    security.as_str(),
                    auth.as_str(),
                    at
                ],
            )?;
        }
        Event::FolderSeen {
            id,
            account_id,
            path,
            delimiter,
            special_use,
        } => {
            db.execute(
                "INSERT INTO folders (id, account_id, path, delimiter, special_use)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (id) DO UPDATE SET
                    path = excluded.path,
                    delimiter = excluded.delimiter,
                    special_use = excluded.special_use,
                    gone_at = NULL",
                params![id, account_id, path, delimiter, special_use],
            )?;
        }
        Event::FolderSelected { id, selected } => {
            db.execute(
                "UPDATE folders SET selected = ?2, decided = 1 WHERE id = ?1",
                params![id, selected],
            )?;
        }
        Event::UidValiditySet {
            folder_id,
            uidvalidity,
            at,
        } => {
            db.execute(
                "UPDATE locations SET gone_at = ?3
                 WHERE folder_id = ?1 AND uidvalidity <> ?2 AND gone_at IS NULL",
                params![folder_id, uidvalidity, at],
            )?;
            db.execute(
                "UPDATE folders SET uidvalidity = ?2, last_uid = 0
                 WHERE id = ?1 AND uidvalidity IS NOT ?2",
                params![folder_id, uidvalidity],
            )?;
        }
        Event::LocationSeen {
            folder_id,
            uidvalidity,
            uid,
            hash,
            flags,
            internal_date,
            at,
        } => {
            db.execute(
                "INSERT INTO locations (folder_id, uidvalidity, uid, message_hash, flags,
                                        internal_date, first_seen_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (folder_id, uidvalidity, uid) DO UPDATE SET
                    flags = excluded.flags,
                    gone_at = NULL",
                params![
                    folder_id,
                    uidvalidity,
                    uid,
                    hash.as_bytes().as_slice(),
                    flags.join(" "),
                    internal_date,
                    at
                ],
            )?;
            db.execute(
                "UPDATE folders SET last_uid = MAX(last_uid, ?3)
                 WHERE id = ?1 AND uidvalidity = ?2",
                params![folder_id, uidvalidity, uid],
            )?;
        }
        Event::FlagsChanged {
            folder_id,
            uidvalidity,
            uid,
            flags,
        } => {
            db.execute(
                "UPDATE locations SET flags = ?4
                 WHERE folder_id = ?1 AND uidvalidity = ?2 AND uid = ?3",
                params![folder_id, uidvalidity, uid, flags.join(" ")],
            )?;
        }
        Event::LocationGone {
            folder_id,
            uidvalidity,
            uid,
            at,
        } => {
            db.execute(
                "UPDATE locations SET gone_at = ?4
                 WHERE folder_id = ?1 AND uidvalidity = ?2 AND uid = ?3 AND gone_at IS NULL",
                params![folder_id, uidvalidity, uid, at],
            )?;
        }
        Event::MessageDeleted { hash, at } => {
            let key = hash.as_bytes().as_slice();
            db.execute(
                "INSERT OR REPLACE INTO deleted_messages (hash, deleted_at) VALUES (?1, ?2)",
                params![key, at],
            )?;
            // What the indexer derived from the message goes with it.
            db.execute(
                "DELETE FROM message_text
                 WHERE rowid IN (SELECT id FROM message_meta WHERE hash = ?1)",
                [key],
            )?;
            db.execute("DELETE FROM message_meta WHERE hash = ?1", [key])?;
            // Its locations stay, so that a sync still knows those UIDs and
            // does not fetch the message again.
            db.execute("DELETE FROM messages WHERE hash = ?1", [key])?;
        }
        Event::CertificatePinned { account_id, sha256 } => {
            db.execute(
                "UPDATE accounts SET certificate_pin = ?2 WHERE id = ?1",
                params![
                    account_id,
                    sha256.as_ref().map(|pin| pin.as_bytes().as_slice())
                ],
            )?;
        }
        Event::Restored {
            account_id,
            folder,
            uidvalidity,
            uid,
            hash,
            at,
        } => {
            db.execute(
                "INSERT OR REPLACE INTO restores
                    (account_id, folder, uidvalidity, message_hash, uid, restored_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    account_id,
                    folder,
                    uidvalidity,
                    hash.as_bytes().as_slice(),
                    uid,
                    at
                ],
            )?;
        }
        Event::AccountFromMailcow { account_id, server } => {
            db.execute(
                "UPDATE accounts SET mailcow = ?2 WHERE id = ?1",
                params![account_id, server],
            )?;
        }
        Event::AccountChanged {
            id,
            name,
            host,
            port,
            security,
        } => {
            db.execute(
                "UPDATE accounts SET name = ?2, host = ?3, port = ?4, security = ?5
                 WHERE id = ?1",
                params![id, name, host, port, security.as_str()],
            )?;
        }
        Event::AccountRemoved { id } => {
            // The messages that are in the archive because of this account
            // alone go with it.
            let only_here = "SELECT l.message_hash FROM locations l
                 JOIN folders f ON f.id = l.folder_id
                 WHERE f.account_id = ?1
                   AND NOT EXISTS (SELECT 1 FROM locations o
                                   JOIN folders g ON g.id = o.folder_id
                                   WHERE o.message_hash = l.message_hash
                                     AND g.account_id <> ?1)";
            db.execute(
                &format!("INSERT OR IGNORE INTO unreferenced_messages (hash) {only_here}"),
                [id],
            )?;
            db.execute(
                &format!(
                    "DELETE FROM message_text
                     WHERE rowid IN (SELECT id FROM message_meta WHERE hash IN ({only_here}))"
                ),
                [id],
            )?;
            db.execute(
                &format!("DELETE FROM message_meta WHERE hash IN ({only_here})"),
                [id],
            )?;
            db.execute(
                &format!("DELETE FROM messages WHERE hash IN ({only_here})"),
                [id],
            )?;
            db.execute(
                "DELETE FROM locations
                 WHERE folder_id IN (SELECT id FROM folders WHERE account_id = ?1)",
                [id],
            )?;
            db.execute("DELETE FROM folders WHERE account_id = ?1", [id])?;
            db.execute("DELETE FROM restores WHERE account_id = ?1", [id])?;
            db.execute("DELETE FROM sync_log WHERE account_id = ?1", [id])?;
            db.execute("DELETE FROM accounts WHERE id = ?1", [id])?;
        }
        Event::SyncFinished {
            account_id,
            started_at,
            finished_at,
            fetched,
            flags_changed,
            gone,
            failed_folders,
            cancelled,
            error,
        } => {
            db.execute(
                "INSERT INTO sync_log
                    (account_id, started_at, finished_at, fetched, flags_changed, gone,
                     failed_folders, cancelled, error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    account_id,
                    started_at,
                    finished_at,
                    *fetched as i64,
                    *flags_changed as i64,
                    *gone as i64,
                    *failed_folders as i64,
                    cancelled,
                    error
                ],
            )?;
        }
        Event::FolderGone { folder_id, at } => {
            db.execute(
                "UPDATE locations SET gone_at = ?2 WHERE folder_id = ?1 AND gone_at IS NULL",
                params![folder_id, at],
            )?;
            db.execute(
                "UPDATE folders SET gone_at = ?2 WHERE id = ?1",
                params![folder_id, at],
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGE_A: &[u8] = b"Subject: prva\r\n\r\nPrva poruka.\r\n";
    const MESSAGE_B: &[u8] = b"Subject: druga\r\n\r\nDruga poruka.\r\n";
    const MESSAGE_C: &[u8] = b"Subject: treca\r\n\r\nTreca poruka.\r\n";

    fn new_account() -> NewAccount {
        NewAccount {
            name: "Ured".into(),
            host: "mail.example.com".into(),
            port: 993,
            username: "ured@example.com".into(),
            security: Security::Tls,
            auth: AuthKind::Password,
        }
    }

    fn seen(folder_id: i64, uid: u32, hash: ContentHash, flags: &[&str], at: i64) -> Event {
        Event::LocationSeen {
            folder_id,
            uidvalidity: 7,
            uid,
            hash,
            flags: flags.iter().map(|flag| flag.to_string()).collect(),
            internal_date: Some(1_700_000_000 + i64::from(uid)),
            at,
        }
    }

    /// An archive with one account, an Inbox and a Sent folder, both at
    /// UIDVALIDITY 7. Returns the archive and the two folder ids.
    fn archive_with_folders(dir: &Path) -> (Archive, i64, i64) {
        let mut archive = Archive::create(dir).unwrap();
        let account = archive.add_account(new_account(), 100).unwrap();
        let inbox = archive
            .see_folder(account, "INBOX", Some("/"), None)
            .unwrap();
        let sent = archive
            .see_folder(account, "Poslano", Some("/"), Some("\\Sent"))
            .unwrap();
        let mut batch = Batch::new();
        for folder_id in [inbox, sent] {
            batch.push(Event::FolderSelected {
                id: folder_id,
                selected: true,
            });
            batch.push(Event::UidValiditySet {
                folder_id,
                uidvalidity: 7,
                at: 100,
            });
        }
        archive.commit(batch).unwrap();
        (archive, inbox, sent)
    }

    /// Everything the database knows, for comparing two states.
    #[derive(Debug, PartialEq)]
    struct Snapshot {
        accounts: Vec<Account>,
        folders: Vec<Folder>,
        locations: Vec<Location>,
        stats: Stats,
    }

    fn snapshot(archive: &Archive) -> Snapshot {
        let accounts = archive.accounts().unwrap();
        let folders: Vec<Folder> = accounts
            .iter()
            .flat_map(|account| archive.folders(account.id).unwrap())
            .collect();
        let locations = folders
            .iter()
            .flat_map(|folder| archive.locations(folder.id).unwrap())
            .collect();
        Snapshot {
            accounts,
            folders,
            locations,
            stats: archive.stats().unwrap(),
        }
    }

    fn record_count(archive: &Archive, kind: RecordKind) -> usize {
        let packs = archive.packs();
        packs
            .pack_ids()
            .unwrap()
            .into_iter()
            .flat_map(|pack_id| packs.scan(pack_id).unwrap())
            .filter(|info| info.as_ref().unwrap().kind == kind)
            .count()
    }

    fn copy_dir(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }

    fn remove_db(dir: &Path) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = fs::remove_file(dir.join(format!("{DB_FILE}{suffix}")));
        }
    }

    #[test]
    fn a_local_account_has_no_server_and_survives_a_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let archive_dir = dir.path().join("arhiva");
        let mut archive = Archive::create(&archive_dir).unwrap();
        let server = archive.add_account(new_account(), 100).unwrap();
        let local = archive.add_local_account("Uvezeno", 200).unwrap();

        let accounts = archive.accounts().unwrap();
        assert!(!accounts[0].is_local());
        assert!(accounts[1].is_local());
        assert_eq!(accounts[1].auth, AuthKind::Local);
        assert_eq!(
            (
                accounts[1].host.as_str(),
                accounts[1].port,
                accounts[1].username.as_str()
            ),
            ("", 0, "")
        );

        // Renaming it must not give it a server by the way.
        archive
            .update_account(
                local,
                "Stara pošta",
                "mail.example.com",
                143,
                Security::Plain,
            )
            .unwrap();
        archive
            .update_account(
                server,
                "Ured 2",
                "imap.example.com",
                143,
                Security::StartTls,
            )
            .unwrap();
        let accounts = archive.accounts().unwrap();
        assert_eq!(accounts[0].host, "imap.example.com");
        assert_eq!(accounts[1].name, "Stara pošta");
        assert_eq!((accounts[1].host.as_str(), accounts[1].port), ("", 0));
        assert_eq!(accounts[1].security, Security::Tls);
        assert!(matches!(
            archive.update_account(99, "x", "", 0, Security::Tls),
            Err(ArchiveError::UnknownAccount(99))
        ));

        let before = snapshot(&archive);
        drop(archive);
        remove_db(&archive_dir);
        assert_eq!(snapshot(&Archive::open(&archive_dir).unwrap()), before);
    }

    #[test]
    fn create_needs_an_empty_directory_and_open_needs_an_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archive_dir = dir.path().join("arhiva");

        assert!(matches!(
            Archive::open(&archive_dir),
            Err(ArchiveError::NotAnArchive(_))
        ));
        drop(Archive::create(&archive_dir).unwrap());
        assert!(matches!(
            Archive::create(&archive_dir),
            Err(ArchiveError::NotEmpty(_))
        ));
        assert_eq!(
            Archive::open(&archive_dir)
                .unwrap()
                .stats()
                .unwrap()
                .messages,
            0
        );
    }

    #[test]
    fn a_second_process_cannot_open_an_archive_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let first = Archive::create(dir.path()).unwrap();

        assert!(matches!(
            Archive::open(dir.path()),
            Err(ArchiveError::Locked)
        ));
        drop(first);
        assert!(Archive::open(dir.path()).is_ok());
    }

    #[test]
    fn a_read_only_archive_follows_a_writer_and_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            Archive::open_read_only(dir.path().join("nema")),
            Err(ArchiveError::NotAnArchive(_))
        ));
        let (mut writer, inbox, _) = archive_with_folders(dir.path());

        // No lock is needed: the writer is still open.
        let mut reader = Archive::open_read_only(dir.path()).unwrap();
        assert!(reader.is_read_only());
        assert!(!writer.is_read_only());
        assert_eq!(reader.accounts().unwrap(), writer.accounts().unwrap());
        assert_eq!(reader.stats().unwrap().messages, 0);

        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(inbox, 1, a, &["\\Seen"], 200));
        writer.commit(batch).unwrap();

        // What the writer commits shows up without reopening.
        assert_eq!(reader.stats().unwrap().messages, 1);
        assert_eq!(reader.read_message(&a).unwrap(), MESSAGE_A);
        assert_eq!(reader.locations(inbox).unwrap().len(), 1);

        let mut batch = Batch::new();
        batch.add_message(MESSAGE_B.to_vec());
        assert!(matches!(reader.commit(batch), Err(ArchiveError::ReadOnly)));
        assert!(matches!(
            reader.select_folder(inbox, false),
            Err(ArchiveError::ReadOnly)
        ));
        drop(reader);
        drop(writer);

        // Without a database there is nothing to read until a writer makes one.
        remove_db(dir.path());
        assert!(matches!(
            Archive::open_read_only(dir.path()),
            Err(ArchiveError::NeedsWriter)
        ));
        drop(Archive::open(dir.path()).unwrap());
        assert_eq!(
            Archive::open_read_only(dir.path())
                .unwrap()
                .stats()
                .unwrap()
                .messages,
            1
        );
    }

    #[test]
    fn a_deleted_message_is_gone_for_good_and_is_not_archived_again() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, sent) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(inbox, 1, a, &[], 200));
        batch.push(seen(inbox, 2, b, &[], 200));
        archive.commit(batch).unwrap();

        archive.delete_message(&a, 300).unwrap();

        assert!(archive.is_deleted(&a).unwrap());
        assert!(!archive.has_message(&a).unwrap());
        assert!(matches!(
            archive.read_message(&a),
            Err(ArchiveError::UnknownMessage(_))
        ));
        assert!(matches!(
            archive.delete_message(&a, 301),
            Err(ArchiveError::UnknownMessage(_))
        ));
        assert_eq!(archive.stats().unwrap().messages, 1);
        // Nothing of it is offered for restoring.
        let restorable = archive.restorable(inbox, Scope::Everything).unwrap();
        assert_eq!(restorable.len(), 1);
        assert_eq!(restorable[0].hash, b);
        // A sync still sees its UID as archived, so it is not fetched again.
        assert!(archive.live_locations(inbox, 7).unwrap().contains_key(&1));

        // The same message turning up elsewhere is not stored anew.
        let records = record_count(&archive, RecordKind::Message);
        let mut batch = Batch::new();
        let again = batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(sent, 9, again, &[], 400));
        archive.commit(batch).unwrap();
        assert_eq!(record_count(&archive, RecordKind::Message), records);
        assert!(!archive.has_message(&a).unwrap());
        assert_eq!(archive.read_message(&b).unwrap(), MESSAGE_B);
        drop(archive);

        // The deletion is in the journal, so a rebuilt database has it too.
        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert!(rebuilt.replay_report().problems.is_empty());
        assert!(rebuilt.is_deleted(&a).unwrap());
        assert!(!rebuilt.has_message(&a).unwrap());
        assert_eq!(rebuilt.stats().unwrap().messages, 1);
    }

    #[test]
    fn compaction_erases_deleted_messages_and_the_archive_carries_on() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let secret = b"Subject: tajna\r\n\r\nOvo mora nestati s diska: lozinka-1234\r\n".to_vec();
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        let gone = batch.add_message(secret.clone());
        let c = batch.add_message(MESSAGE_C.to_vec());
        batch.push(seen(inbox, 1, a, &[], 200));
        batch.push(seen(inbox, 2, gone, &[], 200));
        batch.push(seen(inbox, 3, c, &[], 200));
        archive.commit(batch).unwrap();
        let pack = dir.path().join(PACKS_DIR).join("000001.pack");
        let holds_secret = |path: &Path| {
            let bytes = fs::read(path).unwrap();
            let needle = ContentHash::of(&secret);
            bytes
                .windows(ContentHash::LEN)
                .any(|window| window == needle.as_bytes())
        };

        // Nothing deleted: nothing to do.
        assert_eq!(archive.compact().unwrap(), CompactReport::default());

        archive.delete_message(&gone, 300).unwrap();
        // Deleted, but its record is still in the pack.
        assert!(holds_secret(&pack));
        let size_before = fs::metadata(&pack).unwrap().len();

        let report = archive.compact().unwrap();
        assert_eq!(report.records_removed, 1);
        assert_eq!(report.packs_rewritten, 1);
        assert_eq!(
            size_before - fs::metadata(&pack).unwrap().len(),
            report.bytes_reclaimed
        );
        assert!(!holds_secret(&pack));

        // The messages that moved are found at their new places.
        assert_eq!(archive.read_message(&a).unwrap(), MESSAGE_A);
        assert_eq!(archive.read_message(&c).unwrap(), MESSAGE_C);
        assert!(archive.packs().verify().unwrap().is_ok());
        // Running it again finds nothing more to erase.
        assert_eq!(archive.compact().unwrap().records_removed, 0);

        // The archive goes on as before.
        let mut batch = Batch::new();
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(inbox, 4, b, &[], 400));
        archive.commit(batch).unwrap();
        let before = snapshot(&archive);
        drop(archive);

        let reopened = Archive::open(dir.path()).unwrap();
        assert_eq!(reopened.replay_report().records, 0);
        assert_eq!(snapshot(&reopened), before);
        assert_eq!(reopened.read_message(&b).unwrap(), MESSAGE_B);
        drop(reopened);
        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert!(rebuilt.replay_report().problems.is_empty());
        assert_eq!(snapshot(&rebuilt), before);
        assert!(rebuilt.is_deleted(&gone).unwrap());
    }

    #[test]
    fn a_compaction_cut_short_makes_the_next_opening_rebuild_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(inbox, 1, a, &[], 200));
        archive.commit(batch).unwrap();
        let before = snapshot(&archive);
        // What a crash in the middle of a compaction leaves behind.
        archive
            .db
            .execute("INSERT INTO maintenance (task) VALUES ('compacting')", [])
            .unwrap();
        archive
            .db
            .execute("UPDATE messages SET pack_offset = 1", [])
            .unwrap();
        drop(archive);

        let reopened = Archive::open(dir.path()).unwrap();
        assert!(reopened.replay_report().records > 0);
        assert_eq!(snapshot(&reopened), before);
        assert_eq!(reopened.read_message(&a).unwrap(), MESSAGE_A);
        drop(reopened);
        // Once is enough.
        assert_eq!(
            Archive::open(dir.path()).unwrap().replay_report().records,
            0
        );
    }

    #[test]
    fn a_folder_is_undecided_until_the_user_says_yes_or_no() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let new = archive.see_folder(1, "Novo", Some("/"), None).unwrap();
        let state = |archive: &Archive, id: i64| {
            let folders = archive.folders(1).unwrap();
            let folder = folders.iter().find(|folder| folder.id == id).unwrap();
            (folder.selected, folder.decided)
        };
        assert_eq!(state(&archive, inbox), (true, true));
        assert_eq!(state(&archive, new), (false, false));

        // Saying no is a decision too.
        archive.select_folder(new, false).unwrap();
        assert_eq!(state(&archive, new), (false, true));
        // Seeing the folder again on the server does not reopen the question.
        archive.see_folder(1, "Novo", Some("."), None).unwrap();
        assert_eq!(state(&archive, new), (false, true));
        drop(archive);

        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(state(&rebuilt, new), (false, true));
        assert_eq!(state(&rebuilt, inbox), (true, true));
    }

    #[test]
    fn an_account_from_a_mailcow_server_is_remembered_as_one() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, ..) = archive_with_folders(dir.path());
        assert_eq!(archive.accounts().unwrap()[0].mailcow, None);
        archive.mark_from_mailcow(1, "mail.example.com").unwrap();
        drop(archive);

        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(
            rebuilt.accounts().unwrap()[0].mailcow.as_deref(),
            Some("mail.example.com")
        );
    }

    #[test]
    fn a_pinned_certificate_is_remembered_with_the_account() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, ..) = archive_with_folders(dir.path());
        assert_eq!(archive.accounts().unwrap()[0].certificate_pin, None);

        let pin = ContentHash::of(b"certificate");
        archive.pin_certificate(1, Some(pin)).unwrap();
        assert_eq!(archive.accounts().unwrap()[0].certificate_pin, Some(pin));
        drop(archive);

        let mut rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(rebuilt.accounts().unwrap()[0].certificate_pin, Some(pin));
        rebuilt.pin_certificate(1, None).unwrap();
        assert_eq!(rebuilt.accounts().unwrap()[0].certificate_pin, None);
    }

    #[test]
    fn committed_messages_and_locations_can_be_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());

        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(inbox, 1, a, &["\\Seen"], 200));
        batch.push(seen(inbox, 2, b, &[], 200));
        archive.commit(batch).unwrap();

        assert_eq!(archive.read_message(&a).unwrap(), MESSAGE_A);
        assert_eq!(archive.read_message(&b).unwrap(), MESSAGE_B);
        assert!(matches!(
            archive.read_message(&ContentHash::of(MESSAGE_C)),
            Err(ArchiveError::UnknownMessage(_))
        ));

        let locations = archive.locations(inbox).unwrap();
        assert_eq!(locations.len(), 2);
        assert_eq!(locations[0].hash, a);
        assert_eq!(locations[0].flags, vec!["\\Seen"]);
        assert_eq!(locations[0].first_seen_at, 200);
        assert_eq!(locations[0].gone_at, None);
        assert_eq!(locations[1].flags, Vec::<String>::new());

        let folders = archive.folders(1).unwrap();
        let inbox_row = folders.iter().find(|folder| folder.id == inbox).unwrap();
        assert_eq!(inbox_row.uidvalidity, Some(7));
        assert_eq!(inbox_row.last_uid, 2);
        assert!(inbox_row.selected);
    }

    #[test]
    fn a_message_in_several_folders_is_stored_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, sent) = archive_with_folders(dir.path());

        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(inbox, 1, a, &[], 200));
        archive.commit(batch).unwrap();

        let mut batch = Batch::new();
        let again = batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(sent, 5, again, &[], 300));
        archive.commit(batch).unwrap();

        assert_eq!(again, a);
        assert_eq!(record_count(&archive, RecordKind::Message), 1);
        let stats = archive.stats().unwrap();
        assert_eq!(stats.messages, 1);
        assert_eq!(stats.message_bytes, MESSAGE_A.len() as u64);
        assert_eq!(stats.locations, 2);
    }

    #[test]
    fn flag_changes_and_deletions_update_the_location_but_keep_the_message() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(inbox, 1, a, &[], 200));
        batch.push(seen(inbox, 2, b, &[], 200));
        archive.commit(batch).unwrap();

        let mut batch = Batch::new();
        batch.push(Event::FlagsChanged {
            folder_id: inbox,
            uidvalidity: 7,
            uid: 1,
            flags: vec!["\\Seen".into(), "\\Flagged".into()],
        });
        batch.push(Event::LocationGone {
            folder_id: inbox,
            uidvalidity: 7,
            uid: 2,
            at: 300,
        });
        archive.commit(batch).unwrap();

        let locations = archive.locations(inbox).unwrap();
        assert_eq!(locations[0].flags, vec!["\\Seen", "\\Flagged"]);
        assert_eq!(locations[0].gone_at, None);
        assert_eq!(locations[1].gone_at, Some(300));
        assert_eq!(archive.read_message(&b).unwrap(), MESSAGE_B);
        let stats = archive.stats().unwrap();
        assert_eq!((stats.locations, stats.live_locations), (2, 1));

        // Where the deleted message was, and since when it is gone from there.
        let places = archive.message_places(&b).unwrap();
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].account_name, "Ured");
        assert_eq!(places[0].folder_path, "INBOX");
        assert_eq!(
            (places[0].first_seen_at, places[0].gone_at),
            (200, Some(300))
        );
        assert!(
            archive
                .message_places(&ContentHash::of(MESSAGE_C))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_new_uidvalidity_retires_old_locations_and_restarts_uid_tracking() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(inbox, 40, a, &[], 200));
        archive.commit(batch).unwrap();

        let mut batch = Batch::new();
        batch.push(Event::UidValiditySet {
            folder_id: inbox,
            uidvalidity: 8,
            at: 300,
        });
        batch.push(Event::LocationSeen {
            folder_id: inbox,
            uidvalidity: 8,
            uid: 1,
            hash: a,
            flags: vec![],
            internal_date: None,
            at: 300,
        });
        archive.commit(batch).unwrap();

        let locations = archive.locations(inbox).unwrap();
        assert_eq!(locations.len(), 2);
        assert_eq!(
            (locations[0].uidvalidity, locations[0].gone_at),
            (7, Some(300))
        );
        assert_eq!((locations[1].uidvalidity, locations[1].gone_at), (8, None));
        let folder = &archive.folders(1).unwrap()[0];
        assert_eq!((folder.uidvalidity, folder.last_uid), (Some(8), 1));
        assert_eq!(archive.stats().unwrap().messages, 1);
    }

    #[test]
    fn restorable_messages_follow_the_scope() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(inbox, 2, a, &["\\Seen"], 200));
        batch.push(seen(inbox, 1, b, &[], 200));
        archive.commit(batch).unwrap();
        // B is deleted at 300; C arrives at 400; A shows up a second time.
        let mut batch = Batch::new();
        let c = batch.add_message(MESSAGE_C.to_vec());
        batch.push(Event::LocationGone {
            folder_id: inbox,
            uidvalidity: 7,
            uid: 1,
            at: 300,
        });
        batch.push(seen(inbox, 3, c, &[], 400));
        batch.push(seen(inbox, 4, a, &["\\Flagged"], 400));
        archive.commit(batch).unwrap();

        let hashes = |scope| -> Vec<ContentHash> {
            archive
                .restorable(inbox, scope)
                .unwrap()
                .into_iter()
                .map(|item| item.hash)
                .collect()
        };
        // Oldest first by received date, which `seen` derives from the UID.
        assert_eq!(hashes(Scope::Current), vec![c, a]);
        assert_eq!(hashes(Scope::Everything), vec![b, c, a]);
        assert_eq!(hashes(Scope::At(250)), vec![b, a]);
        assert_eq!(hashes(Scope::At(300)), vec![a]);
        assert_eq!(hashes(Scope::At(100)), Vec::<ContentHash>::new());

        // A message in the folder twice is restored once, with its newest flags.
        let current = archive.restorable(inbox, Scope::Current).unwrap();
        assert_eq!(current[1].flags, vec!["\\Flagged"]);
        assert_eq!(current[1].size, MESSAGE_A.len() as u64);
    }

    #[test]
    fn restores_are_remembered_per_destination_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, _, _) = archive_with_folders(dir.path());
        let (a, b) = (ContentHash::of(MESSAGE_A), ContentHash::of(MESSAGE_B));
        let restored = |uidvalidity, uid, hash| Event::Restored {
            account_id: 1,
            folder: "Vraceno".into(),
            uidvalidity,
            uid,
            hash,
            at: 500,
        };
        let mut batch = Batch::new();
        batch.push(restored(9, Some(1), a));
        batch.push(restored(9, None, b));
        batch.push(restored(10, Some(1), b));
        archive.commit(batch).unwrap();

        let known = archive.restored_by_uid(1, "Vraceno", 9).unwrap();
        assert_eq!(known, HashMap::from([(1, a)]));
        assert!(archive.restored_by_uid(1, "Drugo", 9).unwrap().is_empty());
        drop(archive);

        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert!(rebuilt.replay_report().problems.is_empty());
        assert_eq!(rebuilt.restored_by_uid(1, "Vraceno", 9).unwrap(), known);
    }

    #[test]
    fn an_account_is_renamed_and_moved_to_another_server() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, ..) = archive_with_folders(dir.path());
        archive
            .update_account(1, "Ured", "imap.example.org", 143, Security::StartTls)
            .unwrap();
        let changed = archive.accounts().unwrap().remove(0);
        assert_eq!(
            (changed.name.as_str(), changed.host.as_str(), changed.port),
            ("Ured", "imap.example.org", 143)
        );
        assert_eq!(changed.security, Security::StartTls);
        assert_eq!(changed.username, new_account().username);
        assert!(matches!(
            archive.update_account(9, "x", "y", 1, Security::Tls),
            Err(ArchiveError::UnknownAccount(9))
        ));
        drop(archive);
        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(rebuilt.accounts().unwrap(), vec![changed]);
    }

    #[test]
    fn removing_an_account_takes_only_what_no_other_account_has() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let other = archive
            .add_account(
                NewAccount {
                    username: "druga@example.com".into(),
                    ..new_account()
                },
                150,
            )
            .unwrap();
        let other_inbox = archive.see_folder(other, "INBOX", Some("/"), None).unwrap();
        let mut batch = Batch::new();
        batch.push(Event::UidValiditySet {
            folder_id: other_inbox,
            uidvalidity: 7,
            at: 150,
        });
        let a = batch.add_message(MESSAGE_A.to_vec());
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(inbox, 1, a, &[], 200));
        batch.push(seen(inbox, 2, b, &[], 200));
        batch.push(seen(other_inbox, 1, b, &[], 200));
        archive.commit(batch).unwrap();
        archive
            .record_sync(&SyncRun {
                account_id: 1,
                started_at: 300,
                finished_at: 301,
                ..SyncRun::default()
            })
            .unwrap();
        archive.index_pending(&mut |_| {}).unwrap();
        assert_eq!(archive.messages_only_in(1).unwrap(), 1);
        assert_eq!(archive.messages_only_in(other).unwrap(), 0);

        archive.remove_account(1).unwrap();
        let accounts = archive.accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].id, other);
        assert!(archive.folders(1).unwrap().is_empty());
        assert!(archive.sync_runs(10).unwrap().is_empty());
        // The message both accounts had stays; the other one is gone.
        assert!(!archive.has_message(&a).unwrap());
        assert_eq!(archive.read_message(&b).unwrap(), MESSAGE_B);
        assert_eq!(archive.count(&crate::search::Query::default()).unwrap(), 1);
        assert!(matches!(
            archive.remove_account(1),
            Err(ArchiveError::UnknownAccount(1))
        ));

        // Its bytes leave the packs, and a rebuild comes to the same archive.
        let report = archive.compact().unwrap();
        assert!(report.bytes_reclaimed > 0);
        assert_eq!(record_count(&archive, RecordKind::Message), 1);
        let stats = archive.stats().unwrap();
        drop(archive);
        let mut rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert!(rebuilt.replay_report().problems.is_empty());
        assert_eq!(rebuilt.stats().unwrap(), stats);
        assert_eq!(rebuilt.read_message(&b).unwrap(), MESSAGE_B);

        // Unlike a deleted message, it is archived again when it turns up.
        let mut batch = Batch::new();
        let again = batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(other_inbox, 2, again, &[], 400));
        rebuilt.commit(batch).unwrap();
        assert_eq!(rebuilt.read_message(&a).unwrap(), MESSAGE_A);
        // And is then not something a compaction may take.
        rebuilt.compact().unwrap();
        assert_eq!(rebuilt.read_message(&a).unwrap(), MESSAGE_A);
    }

    #[test]
    fn the_sync_log_is_kept_newest_first_and_survives_a_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, _, _) = archive_with_folders(dir.path());
        let good = SyncRun {
            account_id: 1,
            started_at: 100,
            finished_at: 130,
            fetched: 7,
            flags_changed: 2,
            gone: 1,
            ..SyncRun::default()
        };
        let bad = SyncRun {
            account_id: 1,
            started_at: 200,
            finished_at: 201,
            error: Some("login refused".into()),
            ..SyncRun::default()
        };
        archive.record_sync(&good).unwrap();
        archive.record_sync(&bad).unwrap();
        let log = vec![bad, good];
        assert_eq!(archive.sync_runs(10).unwrap(), log);
        assert_eq!(archive.sync_runs(1).unwrap(), log[..1]);
        drop(archive);

        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(rebuilt.sync_runs(10).unwrap(), log);
    }

    #[test]
    fn a_folder_gives_back_as_many_copies_of_a_message_as_it_held_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        let b = batch.add_message(MESSAGE_B.to_vec());
        let c = batch.add_message(b"Subject: treca\r\n\r\nc\r\n".to_vec());
        // A was in the folder at two places, one after the other, and has
        // left both. B is in it twice. C left it once and is in it again.
        batch.push(seen(inbox, 1, a, &[], 200));
        batch.push(seen(inbox, 2, a, &[], 300));
        batch.push(seen(inbox, 3, b, &[], 200));
        batch.push(seen(inbox, 4, b, &["\\Seen"], 200));
        batch.push(seen(inbox, 5, c, &[], 200));
        batch.push(seen(inbox, 6, c, &[], 400));
        for (uid, at) in [(1, 250), (2, 350), (5, 350)] {
            batch.push(Event::LocationGone {
                folder_id: inbox,
                uidvalidity: 7,
                uid,
                at,
            });
        }
        archive.commit(batch).unwrap();

        let hashes = |items: Vec<RestoreItem>| -> Vec<ContentHash> {
            items.into_iter().map(|item| item.hash).collect()
        };
        assert_eq!(
            hashes(archive.copies(inbox, Scope::Current).unwrap()),
            vec![b, b, c]
        );
        assert_eq!(
            hashes(archive.copies(inbox, Scope::Everything).unwrap()),
            vec![a, b, b, c]
        );
        assert_eq!(
            hashes(archive.copies(inbox, Scope::At(220)).unwrap()),
            vec![a, b, b, c]
        );
        assert_eq!(
            hashes(archive.restorable(inbox, Scope::Everything).unwrap()),
            vec![a, b, c]
        );
        // Of two copies, the newer place tells the flags.
        let current = archive.restorable(inbox, Scope::Current).unwrap();
        assert_eq!(current[0].flags, vec!["\\Seen".to_owned()]);
    }

    #[test]
    fn syncs_that_began_in_the_same_second_each_keep_their_line() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, _, _) = archive_with_folders(dir.path());
        let run = |fetched| SyncRun {
            account_id: 1,
            started_at: 100,
            finished_at: 100,
            fetched,
            ..SyncRun::default()
        };
        for fetched in [5, 0, 3] {
            archive.record_sync(&run(fetched)).unwrap();
        }
        let log = vec![run(3), run(0), run(5)];
        assert_eq!(archive.sync_runs(10).unwrap(), log);
        drop(archive);
        assert_eq!(
            Archive::rebuild(dir.path()).unwrap().sync_runs(10).unwrap(),
            log
        );
    }

    #[test]
    fn the_sync_log_of_an_older_archive_is_carried_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        // The schema as it was before the log got a line per sync.
        let old = MIGRATIONS
            .iter()
            .position(|migration| migration.contains("CREATE TABLE sync_log"))
            .unwrap();
        let db = Connection::open(&path).unwrap();
        for migration in &MIGRATIONS[..old] {
            db.execute_batch(migration).unwrap();
        }
        db.pragma_update(None, "user_version", old as i64).unwrap();
        db.execute_batch(
            "INSERT INTO sync_runs VALUES (1, 200, 230, 4, 0, 0, 0, 0, NULL);
             INSERT INTO sync_runs VALUES (1, 100, 130, 7, 2, 1, 1, 0, 'nije išlo');
             INSERT INTO sync_runs VALUES (2, 100, 110, 1, 0, 0, 0, 1, NULL);",
        )
        .unwrap();
        drop(db);

        let db = open_db(&path).unwrap();
        let rows: Vec<(i64, i64, i64, Option<String>)> = db
            .prepare("SELECT account_id, started_at, fetched, error FROM sync_log ORDER BY id")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (2, 100, 1, None),
                (1, 100, 7, Some("nije išlo".to_owned())),
                (1, 200, 4, None),
            ]
        );
        let gone_at: Option<i64> = db
            .query_row("SELECT MAX(gone_at) FROM folders", [], |row| row.get(0))
            .unwrap();
        assert_eq!(gone_at, None);
    }

    #[test]
    fn a_folder_that_left_the_server_keeps_its_mail_and_can_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, sent) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(sent, 1, a, &[], 200));
        batch.push(seen(sent, 2, b, &["\\Seen"], 200));
        batch.push(seen(inbox, 1, a, &[], 200));
        batch.push(Event::LocationGone {
            folder_id: sent,
            uidvalidity: 7,
            uid: 2,
            at: 300,
        });
        archive.commit(batch).unwrap();

        // Only what was still there leaves with the folder.
        assert_eq!(archive.folder_left_server(sent, 500).unwrap(), 1);
        let folder = |archive: &Archive, id: i64| {
            archive
                .folders(1)
                .unwrap()
                .into_iter()
                .find(|folder| folder.id == id)
                .unwrap()
        };
        assert_eq!(folder(&archive, sent).gone_at, Some(500));
        assert!(folder(&archive, sent).selected);
        assert_eq!(folder(&archive, inbox).gone_at, None);
        let gone: Vec<Option<i64>> = archive
            .locations(sent)
            .unwrap()
            .iter()
            .map(|location| location.gone_at)
            .collect();
        assert_eq!(gone, vec![Some(500), Some(300)]);
        assert_eq!(archive.locations(inbox).unwrap()[0].gone_at, None);
        assert_eq!(archive.read_message(&b).unwrap(), MESSAGE_B);

        let folders = archive.folders(1).unwrap();
        let locations = archive.locations(sent).unwrap();
        drop(archive);
        let mut archive = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(archive.folders(1).unwrap(), folders);
        assert_eq!(archive.locations(sent).unwrap(), locations);

        // The server has a folder of that name again: the same folder, with
        // nothing in it until a sync looks.
        let again = archive
            .see_folder(1, "Poslano", Some("/"), Some("\\Sent"))
            .unwrap();
        assert_eq!(again, sent);
        assert_eq!(folder(&archive, sent).gone_at, None);
        assert_eq!(archive.locations(sent).unwrap(), locations);
        drop(archive);
        let archive = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(folder(&archive, sent).gone_at, None);
    }

    #[test]
    fn an_archive_is_copied_whole_and_the_original_can_then_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let hash = batch.add_message(MESSAGE_A.to_vec());
        batch.push(Event::UidValiditySet {
            folder_id: inbox,
            uidvalidity: 1,
            at: 100,
        });
        batch.push(Event::LocationSeen {
            folder_id: inbox,
            uidvalidity: 1,
            uid: 1,
            hash,
            flags: Vec::new(),
            internal_date: None,
            at: 100,
        });
        archive.commit(batch).unwrap();

        let elsewhere = tempfile::tempdir().unwrap();
        let copy_dir = elsewhere.path().join("kopija");
        let mut steps = Vec::new();
        archive
            .copy_to(&copy_dir, &mut |copied, total| steps.push((copied, total)))
            .unwrap();
        let total = archive.disk_bytes().unwrap();
        assert_eq!(steps.first(), Some(&(0, total)));
        assert_eq!(steps.last(), Some(&(total, total)));
        // A place that already holds something is not written over.
        assert!(matches!(
            archive.copy_to(&copy_dir, &mut |_, _| {}),
            Err(ArchiveError::NotEmpty(_))
        ));

        let copy = Archive::open(&copy_dir).unwrap();
        assert!(copy.replay_report().problems.is_empty());
        assert_eq!(copy.stats().unwrap(), archive.stats().unwrap());
        assert_eq!(copy.read_message(&hash).unwrap(), MESSAGE_A);
        assert!(copy.packs().verify().unwrap().is_ok());

        // The original cannot be removed while it is open.
        assert!(matches!(
            Archive::remove_files(dir.path()),
            Err(ArchiveError::Locked)
        ));
        drop(archive);
        Archive::remove_files(dir.path()).unwrap();
        assert!(!dir.path().exists());
        assert_eq!(copy.read_message(&hash).unwrap(), MESSAGE_A);
    }

    #[test]
    fn seeing_a_known_folder_again_changes_nothing_unless_it_differs() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, sent) = archive_with_folders(dir.path());
        let journal_records = record_count(&archive, RecordKind::Journal);

        assert_eq!(
            archive.see_folder(1, "INBOX", Some("/"), None).unwrap(),
            inbox
        );
        assert_eq!(record_count(&archive, RecordKind::Journal), journal_records);

        assert_eq!(
            archive
                .see_folder(1, "Poslano", Some("."), Some("\\Sent"))
                .unwrap(),
            sent
        );
        assert_eq!(
            record_count(&archive, RecordKind::Journal),
            journal_records + 1
        );
        let folders = archive.folders(1).unwrap();
        let sent_row = folders.iter().find(|folder| folder.id == sent).unwrap();
        assert_eq!(sent_row.delimiter.as_deref(), Some("."));
        assert!(sent_row.selected);
        assert_eq!(sent_row.uidvalidity, Some(7));
    }

    #[test]
    fn a_rejected_batch_changes_no_state_and_leaves_no_journal_record() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let before = snapshot(&archive);
        let journal_records = record_count(&archive, RecordKind::Journal);

        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(inbox, 1, a, &[], 200));
        batch.push(seen(999, 1, a, &[], 200));
        let result = archive.commit(batch);

        assert!(matches!(result, Err(ArchiveError::Db(_))));
        assert_eq!(record_count(&archive, RecordKind::Journal), journal_records);
        assert!(archive.locations(inbox).unwrap().is_empty());
        // The message itself was fetched and is kept.
        assert_eq!(archive.read_message(&a).unwrap(), MESSAGE_A);
        assert_eq!(archive.accounts().unwrap(), before.accounts);
        assert_eq!(archive.folders(1).unwrap(), before.folders);

        let mut batch = Batch::new();
        batch.push(seen(inbox, 1, a, &[], 250));
        archive.commit(batch).unwrap();
        let after = snapshot(&archive);
        drop(archive);

        let reopened = Archive::open(dir.path()).unwrap();
        assert!(reopened.replay_report().problems.is_empty());
        assert_eq!(snapshot(&reopened), after);
    }

    #[test]
    fn the_database_is_rebuilt_identically_from_the_packs() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, sent) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(inbox, 1, a, &["\\Seen"], 200));
        batch.push(seen(inbox, 2, b, &[], 200));
        batch.push(seen(sent, 9, a, &["\\Seen"], 200));
        archive.commit(batch).unwrap();
        let mut batch = Batch::new();
        batch.push(Event::LocationGone {
            folder_id: inbox,
            uidvalidity: 7,
            uid: 2,
            at: 300,
        });
        archive.commit(batch).unwrap();
        let before = snapshot(&archive);
        drop(archive);

        // Reopening an up-to-date archive replays nothing.
        let reopened = Archive::open(dir.path()).unwrap();
        assert_eq!(reopened.replay_report().records, 0);
        assert_eq!(snapshot(&reopened), before);
        drop(reopened);

        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert!(rebuilt.replay_report().problems.is_empty());
        assert!(rebuilt.replay_report().records > 0);
        assert_eq!(snapshot(&rebuilt), before);
        assert_eq!(rebuilt.read_message(&b).unwrap(), MESSAGE_B);
        drop(rebuilt);

        // A missing database file is rebuilt by a plain open as well.
        remove_db(dir.path());
        assert_eq!(snapshot(&Archive::open(dir.path()).unwrap()), before);
    }

    #[test]
    fn opening_catches_the_database_up_with_newer_pack_records() {
        let dir = tempfile::tempdir().unwrap();
        let backup = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(inbox, 1, a, &[], 200));
        archive.commit(batch).unwrap();
        drop(archive);

        // Keep the database as it is now, then commit more: the kept copy is
        // what a crash between the pack write and the database write leaves.
        fs::copy(dir.path().join(DB_FILE), backup.path().join(DB_FILE)).unwrap();
        let mut archive = Archive::open(dir.path()).unwrap();
        let mut batch = Batch::new();
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(inbox, 2, b, &[], 300));
        archive.commit(batch).unwrap();
        let after = snapshot(&archive);
        drop(archive);
        remove_db(dir.path());
        fs::copy(backup.path().join(DB_FILE), dir.path().join(DB_FILE)).unwrap();

        let caught_up = Archive::open(dir.path()).unwrap();
        assert_eq!(caught_up.replay_report().records, 2);
        assert!(caught_up.replay_report().problems.is_empty());
        assert_eq!(snapshot(&caught_up), after);
        assert_eq!(caught_up.read_message(&b).unwrap(), MESSAGE_B);
    }

    #[test]
    fn a_database_ahead_of_the_packs_is_refused_until_rebuilt() {
        let dir = tempfile::tempdir().unwrap();
        let backup = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(inbox, 1, a, &[], 200));
        archive.commit(batch).unwrap();
        let older = snapshot(&archive);
        drop(archive);

        let packs_dir = dir.path().join(PACKS_DIR);
        copy_dir(&packs_dir, backup.path());
        let mut archive = Archive::open(dir.path()).unwrap();
        let mut batch = Batch::new();
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(inbox, 2, b, &[], 300));
        archive.commit(batch).unwrap();
        drop(archive);
        copy_dir(backup.path(), &packs_dir);

        assert!(matches!(
            Archive::open(dir.path()),
            Err(ArchiveError::DatabaseAhead)
        ));
        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(snapshot(&rebuilt), older);
    }

    #[test]
    fn a_commit_the_database_had_no_room_for_is_caught_up_before_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let seen = |hash, uid| Event::LocationSeen {
            folder_id: inbox,
            uidvalidity: 7,
            uid,
            hash,
            flags: Vec::new(),
            internal_date: None,
            at: 200,
        };
        // The database cannot grow by a page; the packs can.
        let pages: i64 = archive
            .db
            .query_row("PRAGMA page_count", [], |row| row.get(0))
            .unwrap();
        let limit = |archive: &Archive, pages: i64| {
            let _: i64 = archive
                .db
                .query_row(&format!("PRAGMA max_page_count = {pages}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
        };
        limit(&archive, pages);
        let mut lost = Batch::new();
        let mut hashes = Vec::new();
        for number in 0..400u32 {
            let hash = lost.add_message(
                format!(
                    "Subject: {number}

bez mjesta"
                )
                .into_bytes(),
            );
            lost.push(seen(hash, number + 1));
            hashes.push(hash);
        }
        let error = archive.commit(lost).unwrap_err();
        assert!(crate::disk_full(&error), "{error:?}");

        // Room again. What the failed commit left in the packs must not
        // drop out of the database's sight when the next one succeeds.
        limit(&archive, 1 << 30);
        let mut next = Batch::new();
        let later = next.add_message(
            b"Subject: kasnije

ima mjesta"
                .to_vec(),
        );
        next.push(seen(later, 1000));
        archive.commit(next).unwrap();
        assert!(archive.has_message(&later).unwrap());
        let known = hashes
            .iter()
            .filter(|hash| archive.has_message(hash).unwrap())
            .count();
        let in_packs = archive
            .packs()
            .scan(1)
            .unwrap()
            .filter(|record| matches!(record, Ok(info) if info.kind == RecordKind::Message))
            .count();
        assert_eq!(known + 1, in_packs, "every message in the packs is known");

        // And the database says the same as one rebuilt from the packs.
        let messages = archive.stats().unwrap().messages;
        drop(archive);
        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(rebuilt.stats().unwrap().messages, messages);
    }

    #[test]
    fn replay_reports_a_damaged_journal_record_and_applies_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = archive_with_folders(dir.path());
        let mut batch = Batch::new();
        let a = batch.add_message(MESSAGE_A.to_vec());
        batch.push(seen(inbox, 1, a, &[], 200));
        archive.commit(batch).unwrap();
        let damaged = {
            let packs = archive.packs();
            packs
                .scan(1)
                .unwrap()
                .map(|info| info.unwrap())
                .filter(|info| info.kind == RecordKind::Journal)
                .last()
                .unwrap()
        };
        let mut batch = Batch::new();
        let b = batch.add_message(MESSAGE_B.to_vec());
        batch.push(seen(inbox, 2, b, &[], 300));
        archive.commit(batch).unwrap();
        drop(archive);

        let pack_path = dir.path().join(PACKS_DIR).join("000001.pack");
        let mut bytes = fs::read(&pack_path).unwrap();
        let last_payload_byte = damaged.end_offset() as usize - 1;
        bytes[last_payload_byte] ^= 0xFF;
        fs::write(&pack_path, bytes).unwrap();

        let rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(rebuilt.replay_report().problems.len(), 1);
        let locations = rebuilt.locations(inbox).unwrap();
        assert_eq!(locations.len(), 1);
        assert_eq!(locations[0].uid, 2);
        // The message whose location was lost is still stored.
        assert_eq!(rebuilt.read_message(&a).unwrap(), MESSAGE_A);
    }
}
