//! Append-only pack files: the durable home of everything in an archive.
//!
//! A pack is a sequence of self-describing records. Each record carries its
//! kind, the SHA-256 of its uncompressed bytes and its payload (zstd-compressed
//! when that helps). Packs are only ever appended to, so a pack that has been
//! copied or backed up once never changes again, except for the newest one.
//! The one exception is [`PackStore::compact`], which rewrites a pack without
//! the records it is told to drop; that is how deleted mail leaves the disk.
//!
//! The database is derived state: it can be rebuilt by scanning the packs.
//! Message records hold raw RFC 822 bytes; journal records hold whatever the
//! layer above needs to replay (where a message was seen, with which flags).
//! This module does not interpret payloads.
//!
//! # File layout
//!
//! ```text
//! file header (16 bytes)
//!   0..8    magic "IMAPBROP"
//!   8..10   format version, u16 LE
//!   10..12  flags, u16 LE (0)
//!   12..16  pack id, u32 LE (must match the file name)
//!
//! record header (60 bytes), followed by `stored_len` payload bytes
//!   0..4    magic "IBR\x01"
//!   4       kind  (1 = message, 2 = journal)
//!   5       codec (0 = raw, 1 = zstd)
//!   6..8    reserved (0)
//!   8..16   raw_len, u64 LE     uncompressed payload length
//!   16..24  stored_len, u64 LE  payload length as stored
//!   24..56  SHA-256 of the uncompressed payload
//!   56..60  first 4 bytes of SHA-256 over header bytes 0..56
//! ```

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::ContentHash;

const FILE_MAGIC: [u8; 8] = *b"IMAPBROP";
const FORMAT_VERSION: u16 = 1;
const FILE_HEADER_LEN: u64 = 16;
const RECORD_MAGIC: [u8; 4] = *b"IBR\x01";
const RECORD_HEADER_LEN: usize = 60;
const RECORD_HEADER_LEN_U64: u64 = RECORD_HEADER_LEN as u64;
const ZSTD_LEVEL: i32 = 3;

/// Offset of the first record in every pack.
pub const FIRST_RECORD_OFFSET: u64 = FILE_HEADER_LEN;

/// Default size at which a pack is closed and a new one is started.
pub const DEFAULT_MAX_PACK_SIZE: u64 = 256 * 1024 * 1024;

pub type Result<T> = std::result::Result<T, PackError>;

#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error("I/O error on {}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{}: not an ImapBro pack file", path.display())]
    BadFileHeader { path: PathBuf },
    #[error("{}: unsupported pack format version {version}", path.display())]
    UnsupportedVersion { path: PathBuf, version: u16 },
    #[error("pack {pack_id}, offset {offset}: {damage}")]
    Corrupt {
        pack_id: u32,
        offset: u64,
        damage: Damage,
    },
    #[error("pack store is open read-only")]
    ReadOnly,
}

/// What is wrong with a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Damage {
    /// The record runs past the end of the file.
    Truncated,
    /// The record header is not a valid header.
    BadHeader,
    UnknownKind(u8),
    UnknownCodec(u8),
    /// The payload could not be decompressed.
    Decompress,
    /// The payload decoded to a different length than the header states.
    LengthMismatch,
    /// The payload does not match the hash in its header.
    HashMismatch,
}

impl fmt::Display for Damage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("record is cut off by the end of the file"),
            Self::BadHeader => f.write_str("invalid record header"),
            Self::UnknownKind(kind) => write!(f, "unknown record kind {kind}"),
            Self::UnknownCodec(codec) => write!(f, "unknown record codec {codec}"),
            Self::Decompress => f.write_str("payload cannot be decompressed"),
            Self::LengthMismatch => f.write_str("payload length differs from its header"),
            Self::HashMismatch => f.write_str("payload does not match its hash"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordKind {
    /// Raw RFC 822 message bytes, exactly as fetched from the server.
    Message,
    /// A journal entry written by the layer above, used to rebuild the database.
    Journal,
}

impl RecordKind {
    fn to_byte(self) -> u8 {
        match self {
            Self::Message => 1,
            Self::Journal => 2,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Message),
            2 => Some(Self::Journal),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Raw,
    Zstd,
}

impl Codec {
    fn to_byte(self) -> u8 {
        match self {
            Self::Raw => 0,
            Self::Zstd => 1,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Raw),
            1 => Some(Self::Zstd),
            _ => None,
        }
    }
}

/// Where a record lives: the pack and the offset of its record header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RecordLocation {
    pub pack_id: u32,
    pub offset: u64,
}

/// A record's header fields, without its payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordInfo {
    pub location: RecordLocation,
    pub kind: RecordKind,
    pub hash: ContentHash,
    /// Uncompressed payload length.
    pub raw_len: u64,
    /// Payload length on disk.
    pub stored_len: u64,
}

impl RecordInfo {
    /// Offset just past this record, where the next one starts.
    pub fn end_offset(&self) -> u64 {
        self.location.offset + RECORD_HEADER_LEN_U64 + self.stored_len
    }
}

/// A record read back from a pack, payload decompressed and hash-checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub info: RecordInfo,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub struct PackOptions {
    /// A new pack is started when the next record would push the current one
    /// past this size. A single record larger than this gets a pack of its own.
    pub max_pack_size: u64,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            max_pack_size: DEFAULT_MAX_PACK_SIZE,
        }
    }
}

/// What [`PackStore::open`] did about an unclean end of the newest pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailRecovery {
    pub pack_id: u32,
    /// Offset at which the unusable bytes start.
    pub offset: u64,
    /// Number of unusable bytes.
    pub bytes: u64,
    pub action: TailAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailAction {
    /// The bytes were an unfinished record or zero fill and were cut off.
    Truncated,
    /// The bytes could not be explained, so the pack was left untouched and
    /// new records go to a new pack.
    Sealed,
}

/// A pack that [`PackStore::compact`] has rewritten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewrittenPack {
    pub pack_id: u32,
    /// For every record that was kept: its header fields at its old place,
    /// and the offset it has now.
    pub moved: Vec<(RecordInfo, u64)>,
    /// The size of the pack file now.
    pub new_len: u64,
}

/// What a compaction did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CompactReport {
    pub packs_rewritten: u64,
    pub records_removed: u64,
    /// How much smaller the pack files are.
    pub bytes_reclaimed: u64,
    /// Packs left alone because they are damaged; see `verify`.
    pub packs_skipped: u64,
}

#[derive(Debug, Default)]
pub struct VerifyReport {
    pub packs: u64,
    /// Records that were read and matched their hash.
    pub records: u64,
    pub raw_bytes: u64,
    pub stored_bytes: u64,
    pub problems: Vec<PackError>,
}

impl VerifyReport {
    pub fn is_ok(&self) -> bool {
        self.problems.is_empty()
    }
}

struct RecordHeader {
    kind: RecordKind,
    codec: Codec,
    raw_len: u64,
    stored_len: u64,
    hash: ContentHash,
}

impl RecordHeader {
    fn encode(&self) -> [u8; RECORD_HEADER_LEN] {
        let mut buf = [0u8; RECORD_HEADER_LEN];
        buf[0..4].copy_from_slice(&RECORD_MAGIC);
        buf[4] = self.kind.to_byte();
        buf[5] = self.codec.to_byte();
        buf[8..16].copy_from_slice(&self.raw_len.to_le_bytes());
        buf[16..24].copy_from_slice(&self.stored_len.to_le_bytes());
        buf[24..56].copy_from_slice(self.hash.as_bytes());
        let check = header_check(&buf[..56]);
        buf[56..60].copy_from_slice(&check);
        buf
    }

    fn decode(buf: &[u8; RECORD_HEADER_LEN]) -> std::result::Result<Self, Damage> {
        if buf[0..4] != RECORD_MAGIC || buf[56..60] != header_check(&buf[..56]) {
            return Err(Damage::BadHeader);
        }
        let kind = RecordKind::from_byte(buf[4]).ok_or(Damage::UnknownKind(buf[4]))?;
        let codec = Codec::from_byte(buf[5]).ok_or(Damage::UnknownCodec(buf[5]))?;
        let mut hash = [0u8; ContentHash::LEN];
        hash.copy_from_slice(&buf[24..56]);
        Ok(Self {
            kind,
            codec,
            raw_len: u64_at(buf, 8),
            stored_len: u64_at(buf, 16),
            hash: ContentHash::from_bytes(hash),
        })
    }

    fn info(&self, location: RecordLocation) -> RecordInfo {
        RecordInfo {
            location,
            kind: self.kind,
            hash: self.hash,
            raw_len: self.raw_len,
            stored_len: self.stored_len,
        }
    }

    /// Turns stored bytes back into the original payload and checks it.
    fn decode_payload(&self, stored: Vec<u8>) -> std::result::Result<Vec<u8>, Damage> {
        let data = match self.codec {
            Codec::Raw => stored,
            Codec::Zstd => {
                let capacity = usize::try_from(self.raw_len).map_err(|_| Damage::LengthMismatch)?;
                zstd::bulk::decompress(&stored, capacity).map_err(|_| Damage::Decompress)?
            }
        };
        if data.len() as u64 != self.raw_len {
            return Err(Damage::LengthMismatch);
        }
        if ContentHash::of(&data) != self.hash {
            return Err(Damage::HashMismatch);
        }
        Ok(data)
    }
}

fn header_check(bytes: &[u8]) -> [u8; 4] {
    let digest = Sha256::digest(bytes);
    [digest[0], digest[1], digest[2], digest[3]]
}

fn u64_at(buf: &[u8], at: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&buf[at..at + 8]);
    u64::from_le_bytes(bytes)
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> PackError + '_ {
    move |source| PackError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Writes a record at the end of a pack file.
fn write_record(file: &mut File, record: &[u8]) -> io::Result<()> {
    // A disk that fills up takes part of a record and refuses the rest.
    #[cfg(feature = "test-hooks")]
    if let Some(fits) = full_disk::fits(record.len()) {
        file.write_all(&record[..fits])?;
        return Err(io::ErrorKind::StorageFull.into());
    }
    file.write_all(record)
}

/// A disk that runs out of room, for tests: with `IMAPBRO_TEST_DISK_BYTES`
/// set, the records of this process fit until that many bytes are written,
/// and from then on nothing does.
#[cfg(feature = "test-hooks")]
mod full_disk {
    use std::sync::Mutex;
    use std::sync::OnceLock;

    static ROOM: OnceLock<Option<Mutex<usize>>> = OnceLock::new();

    /// `None` if a record of `len` bytes fits; else how much of it does.
    pub fn fits(len: usize) -> Option<usize> {
        let room = ROOM.get_or_init(|| {
            let bytes = std::env::var("IMAPBRO_TEST_DISK_BYTES").ok()?;
            Some(Mutex::new(bytes.parse().ok()?))
        });
        let mut room = room.as_ref()?.lock().ok()?;
        if len <= *room {
            *room -= len;
            None
        } else {
            Some(std::mem::take(&mut *room))
        }
    }
}

fn pack_file_name(pack_id: u32) -> String {
    format!("{pack_id:06}.pack")
}

fn parse_pack_file_name(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".pack")?;
    if stem.len() < 6 || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stem.parse().ok()
}

fn encode_file_header(pack_id: u32) -> [u8; FILE_HEADER_LEN as usize] {
    let mut buf = [0u8; FILE_HEADER_LEN as usize];
    buf[0..8].copy_from_slice(&FILE_MAGIC);
    buf[8..10].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    buf[12..16].copy_from_slice(&pack_id.to_le_bytes());
    buf
}

/// Reads and checks the file header, leaving the reader just past it.
fn check_file_header(reader: &mut impl Read, path: &Path, pack_id: u32) -> Result<()> {
    let mut buf = [0u8; FILE_HEADER_LEN as usize];
    reader.read_exact(&mut buf).map_err(|source| {
        if source.kind() == io::ErrorKind::UnexpectedEof {
            PackError::BadFileHeader {
                path: path.to_path_buf(),
            }
        } else {
            io_error(path)(source)
        }
    })?;
    if buf[0..8] != FILE_MAGIC {
        return Err(PackError::BadFileHeader {
            path: path.to_path_buf(),
        });
    }
    let version = u16::from_le_bytes([buf[8], buf[9]]);
    if version != FORMAT_VERSION {
        return Err(PackError::UnsupportedVersion {
            path: path.to_path_buf(),
            version,
        });
    }
    if u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]) != pack_id {
        return Err(PackError::BadFileHeader {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

struct ActivePack {
    id: u32,
    path: PathBuf,
    file: File,
    len: u64,
}

/// A directory of pack files.
pub struct PackStore {
    dir: PathBuf,
    max_pack_size: u64,
    read_only: bool,
    active: Option<ActivePack>,
    next_id: u32,
    tail_recovery: Option<TailRecovery>,
}

impl PackStore {
    /// Opens the store for reading and appending, creating the directory if
    /// needed.
    ///
    /// If the newest pack ends in an unfinished record (the process died while
    /// writing), the unfinished bytes are cut off. See [`Self::tail_recovery`].
    /// Only one writer may have a store open at a time; that is enforced by the
    /// layer above.
    pub fn open(dir: impl AsRef<Path>, options: PackOptions) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir).map_err(io_error(&dir))?;
        let mut store = Self {
            dir,
            max_pack_size: options.max_pack_size,
            read_only: false,
            active: None,
            next_id: 1,
            tail_recovery: None,
        };
        if let Some(&last) = store.pack_ids()?.last() {
            store.next_id = last + 1;
            store.resume_pack(last)?;
        }
        Ok(store)
    }

    /// Opens an existing store without changing anything on disk.
    pub fn open_read_only(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::read_dir(&dir).map_err(io_error(&dir))?;
        Ok(Self {
            dir,
            max_pack_size: DEFAULT_MAX_PACK_SIZE,
            read_only: true,
            active: None,
            next_id: 0,
            tail_recovery: None,
        })
    }

    /// What `open` had to do about the end of the newest pack, if anything.
    pub fn tail_recovery(&self) -> Option<TailRecovery> {
        self.tail_recovery
    }

    /// Ids of all packs in the store, ascending.
    pub fn pack_ids(&self) -> Result<Vec<u32>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(io_error(&self.dir))? {
            let entry = entry.map_err(io_error(&self.dir))?;
            if let Some(id) = entry.file_name().to_str().and_then(parse_pack_file_name) {
                ids.push(id);
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    fn pack_path(&self, pack_id: u32) -> PathBuf {
        self.dir.join(pack_file_name(pack_id))
    }

    /// Appends a record and returns where it went.
    ///
    /// The record is handed to the operating system but not forced to disk;
    /// call [`Self::sync`] before recording elsewhere that it exists.
    pub fn append(&mut self, kind: RecordKind, data: &[u8]) -> Result<RecordInfo> {
        if self.read_only {
            return Err(PackError::ReadOnly);
        }
        let compressed = zstd::bulk::compress(data, ZSTD_LEVEL).map_err(io_error(&self.dir))?;
        let (codec, stored) = if compressed.len() < data.len() {
            (Codec::Zstd, compressed.as_slice())
        } else {
            (Codec::Raw, data)
        };
        let header = RecordHeader {
            kind,
            codec,
            raw_len: data.len() as u64,
            stored_len: stored.len() as u64,
            hash: ContentHash::of(data),
        };
        let mut record = Vec::with_capacity(RECORD_HEADER_LEN + stored.len());
        record.extend_from_slice(&header.encode());
        record.extend_from_slice(stored);

        let active = self.active_for(record.len() as u64)?;
        let location = RecordLocation {
            pack_id: active.id,
            offset: active.len,
        };
        if let Err(source) = write_record(&mut active.file, &record) {
            // Drop whatever part of the record made it out, so the next append
            // does not land behind garbage. If this fails too, `open` cleans up.
            let _ = active.file.set_len(active.len);
            let _ = active.file.seek(SeekFrom::Start(active.len));
            return Err(io_error(&active.path)(source));
        }
        active.len += record.len() as u64;
        Ok(header.info(location))
    }

    /// Forces everything appended so far to disk.
    pub fn sync(&mut self) -> Result<()> {
        if let Some(active) = &self.active {
            active.file.sync_data().map_err(io_error(&active.path))?;
        }
        Ok(())
    }

    /// Reads one record, decompressing it and checking it against its hash.
    pub fn read(&self, location: RecordLocation) -> Result<Record> {
        let corrupt = |damage| PackError::Corrupt {
            pack_id: location.pack_id,
            offset: location.offset,
            damage,
        };
        let path = self.pack_path(location.pack_id);
        let mut file = File::open(&path).map_err(io_error(&path))?;
        let len = file.metadata().map_err(io_error(&path))?.len();
        let payload_start = location
            .offset
            .checked_add(RECORD_HEADER_LEN_U64)
            .filter(|&start| location.offset >= FILE_HEADER_LEN && start <= len)
            .ok_or_else(|| corrupt(Damage::Truncated))?;

        file.seek(SeekFrom::Start(location.offset))
            .map_err(io_error(&path))?;
        let mut buf = [0u8; RECORD_HEADER_LEN];
        file.read_exact(&mut buf).map_err(io_error(&path))?;
        let header = RecordHeader::decode(&buf).map_err(corrupt)?;
        if header.stored_len > len - payload_start {
            return Err(corrupt(Damage::Truncated));
        }
        let mut stored = vec![0u8; header.stored_len as usize];
        file.read_exact(&mut stored).map_err(io_error(&path))?;
        let data = header.decode_payload(stored).map_err(corrupt)?;
        Ok(Record {
            info: header.info(location),
            data,
        })
    }

    /// Walks the record headers of one pack without reading payloads.
    ///
    /// Iteration ends after the first error.
    pub fn scan(&self, pack_id: u32) -> Result<impl Iterator<Item = Result<RecordInfo>> + use<>> {
        self.scan_from(pack_id, FIRST_RECORD_OFFSET)
    }

    /// Like [`Self::scan`], starting at `offset`, which must be the offset of a
    /// record or the end of the pack.
    pub fn scan_from(
        &self,
        pack_id: u32,
        offset: u64,
    ) -> Result<impl Iterator<Item = Result<RecordInfo>> + use<>> {
        Ok(self
            .scan_inner(pack_id, offset, false)?
            .map(|item| item.map(|(info, _)| info)))
    }

    /// Walks one pack, reading and hash-checking every record.
    ///
    /// A record whose payload is damaged yields an error and iteration goes on
    /// with the next record; a damaged record header ends the iteration.
    pub fn scan_records(
        &self,
        pack_id: u32,
    ) -> Result<impl Iterator<Item = Result<Record>> + use<>> {
        Ok(self
            .scan_inner(pack_id, FIRST_RECORD_OFFSET, true)?
            .map(|item| {
                item.map(|(info, data)| Record {
                    info,
                    data: data.unwrap_or_default(),
                })
            }))
    }

    fn scan_inner(&self, pack_id: u32, start: u64, load: bool) -> Result<PackScan> {
        let path = self.pack_path(pack_id);
        let file = File::open(&path).map_err(io_error(&path))?;
        let len = file.metadata().map_err(io_error(&path))?.len();
        let mut reader = BufReader::new(file);
        check_file_header(&mut reader, &path, pack_id)?;
        if start < FIRST_RECORD_OFFSET || start > len {
            return Err(PackError::Corrupt {
                pack_id,
                offset: start,
                damage: Damage::Truncated,
            });
        }
        reader
            .seek(SeekFrom::Start(start))
            .map_err(io_error(&path))?;
        Ok(PackScan {
            pack_id,
            path,
            reader,
            len,
            offset: start,
            load,
            done: false,
        })
    }

    /// Size of a pack file in bytes, or `None` if there is no such pack.
    pub fn pack_len(&self, pack_id: u32) -> Result<Option<u64>> {
        let path = self.pack_path(pack_id);
        match fs::metadata(&path) {
            Ok(metadata) => Ok(Some(metadata.len())),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(io_error(&path)(source)),
        }
    }

    /// Reads every record of every pack and checks it against its hash.
    ///
    /// Damage is collected in the report; only a failure to list the store
    /// directory is returned as an error.
    pub fn verify(&self) -> Result<VerifyReport> {
        self.verify_with(&mut |_, _| {})
    }

    /// [`Self::verify`], telling `progress` now and then how many bytes of
    /// the packs have been read and how many there are.
    pub fn verify_with(&self, progress: &mut dyn FnMut(u64, u64)) -> Result<VerifyReport> {
        /// Records between two reports of progress.
        const STEP: u64 = 200;
        let mut report = VerifyReport::default();
        let pack_ids = self.pack_ids()?;
        let mut sizes = Vec::with_capacity(pack_ids.len());
        for pack_id in &pack_ids {
            sizes.push(self.pack_len(*pack_id)?.unwrap_or(0));
        }
        let total: u64 = sizes.iter().sum();
        let mut before = 0;
        progress(0, total);
        for (pack_id, size) in pack_ids.into_iter().zip(sizes) {
            let pack_start = before;
            before += size;
            report.packs += 1;
            let scan = match self.scan_inner(pack_id, FIRST_RECORD_OFFSET, true) {
                Ok(scan) => scan,
                Err(error) => {
                    report.problems.push(error);
                    continue;
                }
            };
            for item in scan {
                match item {
                    Ok((info, _)) => {
                        report.records += 1;
                        report.raw_bytes += info.raw_len;
                        report.stored_bytes += info.stored_len;
                        if report.records % STEP == 0 {
                            progress((pack_start + info.end_offset()).min(total), total);
                        }
                    }
                    Err(error) => report.problems.push(error),
                }
            }
            progress(before, total);
        }
        Ok(report)
    }

    /// Rewrites every pack that holds a record `is_dead` points out, without
    /// those records, and tells `rewritten` about each pack as soon as its
    /// file has been replaced. If `rewritten` returns false the compaction
    /// stops there.
    ///
    /// Each pack is written anew beside the old file and then put in its
    /// place in one step, so a pack file is at every moment either the old
    /// one or the new one, whole. Records keep their order; only their
    /// offsets change, which is what `rewritten` is for. A damaged pack is
    /// left as it is.
    pub fn compact(
        &mut self,
        is_dead: &dyn Fn(&RecordInfo) -> bool,
        rewritten: &mut dyn FnMut(&RewrittenPack) -> bool,
    ) -> Result<CompactReport> {
        if self.read_only {
            return Err(PackError::ReadOnly);
        }
        let mut report = CompactReport::default();
        // Nothing may hold a pack open while its file is being replaced.
        if let Some(active) = self.active.take() {
            active.file.sync_all().map_err(io_error(&active.path))?;
        }
        let pack_ids = self.pack_ids()?;
        for &pack_id in &pack_ids {
            let scanned: Result<Vec<RecordInfo>> =
                self.scan(pack_id).and_then(|records| records.collect());
            let Ok(records) = scanned else {
                report.packs_skipped += 1;
                continue;
            };
            if !records.iter().any(is_dead) {
                continue;
            }

            let path = self.pack_path(pack_id);
            let temporary = path.with_extension("pack.tmp");
            let old_len = fs::metadata(&path).map_err(io_error(&path))?.len();
            let mut source = File::open(&path).map_err(io_error(&path))?;
            let mut target = File::create(&temporary).map_err(io_error(&temporary))?;
            target
                .write_all(&encode_file_header(pack_id))
                .map_err(io_error(&temporary))?;
            let mut new_len = FILE_HEADER_LEN;
            let mut moved = Vec::new();
            for record in records {
                if is_dead(&record) {
                    report.records_removed += 1;
                    continue;
                }
                // Copied as stored, header and all: nothing is re-encoded.
                let len = (record.end_offset() - record.location.offset) as usize;
                let mut bytes = vec![0u8; len];
                source
                    .seek(SeekFrom::Start(record.location.offset))
                    .map_err(io_error(&path))?;
                source.read_exact(&mut bytes).map_err(io_error(&path))?;
                target.write_all(&bytes).map_err(io_error(&temporary))?;
                moved.push((record, new_len));
                new_len += len as u64;
            }
            target.sync_all().map_err(io_error(&temporary))?;
            drop(target);
            drop(source);
            fs::rename(&temporary, &path).map_err(io_error(&path))?;

            report.packs_rewritten += 1;
            report.bytes_reclaimed += old_len.saturating_sub(new_len);
            if !rewritten(&RewrittenPack {
                pack_id,
                moved,
                new_len,
            }) {
                break;
            }
        }
        if let Some(&last) = pack_ids.last() {
            self.resume_pack(last)?;
        }
        Ok(report)
    }

    /// Returns the pack the next record of `record_len` bytes goes into.
    fn active_for(&mut self, record_len: u64) -> Result<&mut ActivePack> {
        let max = self.max_pack_size;
        let full = self
            .active
            .take_if(|active| active.len > FILE_HEADER_LEN && active.len + record_len > max);
        if let Some(full) = full {
            full.file.sync_all().map_err(io_error(&full.path))?;
        }
        if self.active.is_none() {
            let created = self.create_pack()?;
            self.active = Some(created);
        }
        Ok(self.active.as_mut().expect("active pack was just ensured"))
    }

    fn create_pack(&mut self) -> Result<ActivePack> {
        let id = self.next_id;
        let path = self.pack_path(id);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(io_error(&path))?;
        file.write_all(&encode_file_header(id))
            .map_err(io_error(&path))?;
        self.next_id += 1;
        Ok(ActivePack {
            id,
            path,
            file,
            len: FILE_HEADER_LEN,
        })
    }

    /// Makes the newest existing pack the active one, repairing its end first.
    /// Leaves `active` empty if the pack is full or had to be sealed.
    fn resume_pack(&mut self, pack_id: u32) -> Result<()> {
        let path = self.pack_path(pack_id);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(io_error(&path))?;
        let len = file.metadata().map_err(io_error(&path))?.len();

        if len < FILE_HEADER_LEN {
            // Died while creating the pack: too short to hold any record.
            file.set_len(0).map_err(io_error(&path))?;
            file.seek(SeekFrom::Start(0)).map_err(io_error(&path))?;
            file.write_all(&encode_file_header(pack_id))
                .map_err(io_error(&path))?;
            self.tail_recovery = Some(TailRecovery {
                pack_id,
                offset: 0,
                bytes: len,
                action: TailAction::Truncated,
            });
            self.active = Some(ActivePack {
                id: pack_id,
                path,
                file,
                len: FILE_HEADER_LEN,
            });
            return Ok(());
        }

        check_file_header(&mut file, &path, pack_id)?;

        // Walk the record headers to find where the valid records end.
        let mut end = FILE_HEADER_LEN;
        let mut safe_to_cut = true;
        while end < len {
            let remaining = len - end;
            if remaining < RECORD_HEADER_LEN_U64 {
                break;
            }
            let mut buf = [0u8; RECORD_HEADER_LEN];
            file.seek(SeekFrom::Start(end)).map_err(io_error(&path))?;
            file.read_exact(&mut buf).map_err(io_error(&path))?;
            match RecordHeader::decode(&buf) {
                Ok(header) if header.stored_len <= remaining - RECORD_HEADER_LEN_U64 => {
                    end += RECORD_HEADER_LEN_U64 + header.stored_len;
                }
                // A valid header whose payload was never finished.
                Ok(_) => break,
                Err(_) => {
                    // Not a header at all. Zero fill is what a crash leaves
                    // behind and holds no data; anything else is left alone.
                    safe_to_cut = is_zero_from(&mut file, end).map_err(io_error(&path))?;
                    break;
                }
            }
        }

        if end < len {
            let action = if safe_to_cut {
                file.set_len(end).map_err(io_error(&path))?;
                TailAction::Truncated
            } else {
                TailAction::Sealed
            };
            self.tail_recovery = Some(TailRecovery {
                pack_id,
                offset: end,
                bytes: len - end,
                action,
            });
            if action == TailAction::Sealed {
                return Ok(());
            }
        }

        if end < self.max_pack_size {
            file.seek(SeekFrom::Start(end)).map_err(io_error(&path))?;
            self.active = Some(ActivePack {
                id: pack_id,
                path,
                file,
                len: end,
            });
        }
        Ok(())
    }
}

fn is_zero_from(file: &mut File, offset: u64) -> io::Result<bool> {
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            return Ok(true);
        }
        if buf[..read].iter().any(|&byte| byte != 0) {
            return Ok(false);
        }
    }
}

struct PackScan {
    pack_id: u32,
    path: PathBuf,
    reader: BufReader<File>,
    len: u64,
    offset: u64,
    load: bool,
    done: bool,
}

impl PackScan {
    /// Ends the iteration with a structural error at the current offset.
    fn fail(&mut self, damage: Damage) -> PackError {
        self.done = true;
        PackError::Corrupt {
            pack_id: self.pack_id,
            offset: self.offset,
            damage,
        }
    }

    fn fail_io(&mut self, source: io::Error) -> PackError {
        self.done = true;
        io_error(&self.path)(source)
    }
}

impl Iterator for PackScan {
    type Item = Result<(RecordInfo, Option<Vec<u8>>)>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.offset >= self.len {
            return None;
        }
        let remaining = self.len - self.offset;
        if remaining < RECORD_HEADER_LEN_U64 {
            return Some(Err(self.fail(Damage::Truncated)));
        }
        let mut buf = [0u8; RECORD_HEADER_LEN];
        if let Err(source) = self.reader.read_exact(&mut buf) {
            return Some(Err(self.fail_io(source)));
        }
        let header = match RecordHeader::decode(&buf) {
            Ok(header) => header,
            Err(damage) => return Some(Err(self.fail(damage))),
        };
        if header.stored_len > remaining - RECORD_HEADER_LEN_U64 {
            return Some(Err(self.fail(Damage::Truncated)));
        }
        let location = RecordLocation {
            pack_id: self.pack_id,
            offset: self.offset,
        };
        let info = header.info(location);

        if !self.load {
            if let Err(source) = self.reader.seek_relative(header.stored_len as i64) {
                return Some(Err(self.fail_io(source)));
            }
            self.offset += RECORD_HEADER_LEN_U64 + header.stored_len;
            return Some(Ok((info, None)));
        }

        let mut stored = vec![0u8; header.stored_len as usize];
        if let Err(source) = self.reader.read_exact(&mut stored) {
            return Some(Err(self.fail_io(source)));
        }
        self.offset += RECORD_HEADER_LEN_U64 + header.stored_len;
        // The record's extent is known, so payload damage does not stop the scan.
        Some(match header.decode_payload(stored) {
            Ok(data) => Ok((info, Some(data))),
            Err(damage) => Err(PackError::Corrupt {
                pack_id: location.pack_id,
                offset: location.offset,
                damage,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGE: &[u8] = b"From: ivan@example.com\r\nTo: ana@example.com\r\n\
        Subject: Ponuda\r\n\r\nPozdrav, u privitku je ponuda. Pozdrav, pozdrav, pozdrav.\r\n";

    fn small_packs() -> PackOptions {
        PackOptions { max_pack_size: 200 }
    }

    /// Bytes that zstd cannot shrink.
    fn incompressible(len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len + ContentHash::LEN);
        let mut block = ContentHash::of(b"seed");
        while out.len() < len {
            out.extend_from_slice(block.as_bytes());
            block = ContentHash::of(block.as_bytes());
        }
        out.truncate(len);
        out
    }

    fn infos(store: &PackStore, pack_id: u32) -> Vec<RecordInfo> {
        store
            .scan(pack_id)
            .unwrap()
            .collect::<Result<Vec<_>>>()
            .unwrap()
    }

    fn pack_file(dir: &Path, pack_id: u32) -> PathBuf {
        dir.join(pack_file_name(pack_id))
    }

    #[test]
    fn appended_records_read_back_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PackStore::open(dir.path(), PackOptions::default()).unwrap();

        let message = store.append(RecordKind::Message, MESSAGE).unwrap();
        let journal = store.append(RecordKind::Journal, b"{}").unwrap();
        let empty = store.append(RecordKind::Journal, b"").unwrap();
        store.sync().unwrap();

        assert_eq!(message.hash, ContentHash::of(MESSAGE));
        assert_eq!(message.location.pack_id, 1);
        assert_eq!(message.location.offset, FILE_HEADER_LEN);

        let read = store.read(message.location).unwrap();
        assert_eq!(read.data, MESSAGE);
        assert_eq!(read.info, message);
        assert_eq!(store.read(journal.location).unwrap().data, b"{}");
        assert_eq!(
            store.read(journal.location).unwrap().info.kind,
            RecordKind::Journal
        );
        assert_eq!(store.read(empty.location).unwrap().data, b"");
        assert_eq!(infos(&store, 1), vec![message, journal, empty]);
    }

    #[test]
    fn compression_is_used_only_when_it_helps() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PackStore::open(dir.path(), PackOptions::default()).unwrap();

        let repetitive = MESSAGE.repeat(20);
        let random = incompressible(1000);
        let shrunk = store.append(RecordKind::Message, &repetitive).unwrap();
        let kept = store.append(RecordKind::Message, &random).unwrap();

        assert!(shrunk.stored_len < shrunk.raw_len);
        assert_eq!(kept.stored_len, kept.raw_len);
        assert_eq!(store.read(shrunk.location).unwrap().data, repetitive);
        assert_eq!(store.read(kept.location).unwrap().data, random);
    }

    #[test]
    fn a_full_pack_rolls_over_and_reopening_continues_the_newest_pack() {
        let dir = tempfile::tempdir().unwrap();
        let data = incompressible(100);

        let mut store = PackStore::open(dir.path(), small_packs()).unwrap();
        let first = store.append(RecordKind::Message, &data).unwrap();
        let second = store.append(RecordKind::Message, &data).unwrap();
        assert_eq!(first.location.pack_id, 1);
        assert_eq!(second.location.pack_id, 2);
        drop(store);

        let mut store = PackStore::open(dir.path(), PackOptions::default()).unwrap();
        assert_eq!(store.tail_recovery(), None);
        let third = store.append(RecordKind::Message, &data).unwrap();
        assert_eq!(third.location.pack_id, 2);
        assert_eq!(store.pack_ids().unwrap(), vec![1, 2]);
        assert_eq!(infos(&store, 2), vec![second, third]);
        assert_eq!(store.read(first.location).unwrap().data, data);
    }

    #[test]
    fn a_record_larger_than_the_pack_limit_is_still_stored() {
        let dir = tempfile::tempdir().unwrap();
        let big = incompressible(1000);
        let mut store = PackStore::open(dir.path(), small_packs()).unwrap();

        let info = store.append(RecordKind::Message, &big).unwrap();

        assert_eq!(info.location.pack_id, 1);
        assert_eq!(store.read(info.location).unwrap().data, big);
    }

    #[test]
    fn an_unfinished_record_at_the_end_is_cut_off_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PackStore::open(dir.path(), PackOptions::default()).unwrap();
        let first = store.append(RecordKind::Message, MESSAGE).unwrap();
        let second = store.append(RecordKind::Message, b"second").unwrap();
        let torn = store
            .append(RecordKind::Message, &incompressible(500))
            .unwrap();
        drop(store);

        let path = pack_file(dir.path(), 1);
        let full_len = fs::metadata(&path).unwrap().len();
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(full_len - 100).unwrap();
        drop(file);

        let mut store = PackStore::open(dir.path(), PackOptions::default()).unwrap();
        assert_eq!(
            store.tail_recovery(),
            Some(TailRecovery {
                pack_id: 1,
                offset: torn.location.offset,
                bytes: full_len - 100 - torn.location.offset,
                action: TailAction::Truncated,
            })
        );
        assert_eq!(infos(&store, 1), vec![first, second]);

        let next = store
            .append(RecordKind::Message, b"after recovery")
            .unwrap();
        assert_eq!(next.location, torn.location);
        assert!(store.verify().unwrap().is_ok());
    }

    #[test]
    fn zero_fill_at_the_end_is_cut_off_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PackStore::open(dir.path(), PackOptions::default()).unwrap();
        let first = store.append(RecordKind::Message, MESSAGE).unwrap();
        drop(store);

        let path = pack_file(dir.path(), 1);
        let clean_len = fs::metadata(&path).unwrap().len();
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[0u8; 300]).unwrap();
        drop(file);

        let store = PackStore::open(dir.path(), PackOptions::default()).unwrap();
        assert_eq!(
            store.tail_recovery().map(|recovery| recovery.action),
            Some(TailAction::Truncated)
        );
        assert_eq!(fs::metadata(&path).unwrap().len(), clean_len);
        assert_eq!(infos(&store, 1), vec![first]);
    }

    #[test]
    fn unexplained_bytes_at_the_end_are_kept_and_the_pack_is_sealed() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PackStore::open(dir.path(), PackOptions::default()).unwrap();
        let first = store.append(RecordKind::Message, MESSAGE).unwrap();
        drop(store);

        let path = pack_file(dir.path(), 1);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[0xAB; 300]).unwrap();
        drop(file);
        let damaged_len = fs::metadata(&path).unwrap().len();

        let mut store = PackStore::open(dir.path(), PackOptions::default()).unwrap();
        assert_eq!(
            store.tail_recovery().map(|recovery| recovery.action),
            Some(TailAction::Sealed)
        );
        assert_eq!(fs::metadata(&path).unwrap().len(), damaged_len);

        let next = store.append(RecordKind::Message, b"new pack").unwrap();
        assert_eq!(next.location.pack_id, 2);
        assert_eq!(store.read(first.location).unwrap().data, MESSAGE);

        let report = store.verify().unwrap();
        assert_eq!(report.records, 2);
        assert_eq!(report.problems.len(), 1);
        assert!(matches!(
            report.problems[0],
            PackError::Corrupt {
                pack_id: 1,
                damage: Damage::BadHeader,
                ..
            }
        ));
    }

    #[test]
    fn a_damaged_payload_is_reported_and_the_records_after_it_survive() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PackStore::open(dir.path(), PackOptions::default()).unwrap();
        let first = store.append(RecordKind::Message, MESSAGE).unwrap();
        let damaged = store
            .append(RecordKind::Message, &incompressible(200))
            .unwrap();
        let last = store.append(RecordKind::Message, b"last").unwrap();
        drop(store);

        let path = pack_file(dir.path(), 1);
        let mut bytes = fs::read(&path).unwrap();
        let payload_at = (damaged.location.offset + RECORD_HEADER_LEN_U64) as usize;
        bytes[payload_at + 10] ^= 0xFF;
        fs::write(&path, bytes).unwrap();

        let store = PackStore::open_read_only(dir.path()).unwrap();
        assert!(matches!(
            store.read(damaged.location),
            Err(PackError::Corrupt {
                damage: Damage::HashMismatch,
                ..
            })
        ));
        assert_eq!(store.read(first.location).unwrap().data, MESSAGE);
        assert_eq!(store.read(last.location).unwrap().data, b"last");

        let report = store.verify().unwrap();
        assert_eq!(report.packs, 1);
        assert_eq!(report.records, 2);
        assert_eq!(report.problems.len(), 1);

        let scanned: Vec<_> = store.scan_records(1).unwrap().collect();
        assert_eq!(scanned.len(), 3);
        assert!(scanned[1].is_err());
        assert_eq!(scanned[2].as_ref().unwrap().data, b"last");
    }

    #[test]
    fn compaction_drops_the_records_it_is_told_to_and_keeps_the_rest_readable() {
        let dir = tempfile::tempdir().unwrap();
        let options = PackOptions { max_pack_size: 400 };
        let mut store = PackStore::open(dir.path(), options).unwrap();
        let bodies: Vec<Vec<u8>> = (0..6u8)
            .map(|number| {
                let mut body = incompressible(150);
                body[0] = number;
                body
            })
            .collect();
        let infos: Vec<RecordInfo> = bodies
            .iter()
            .map(|body| store.append(RecordKind::Message, body).unwrap())
            .collect();
        let journal = store
            .append(RecordKind::Journal, b"{\"keep\":true}")
            .unwrap();
        assert!(store.pack_ids().unwrap().len() >= 3);
        let size_before: u64 = store
            .pack_ids()
            .unwrap()
            .into_iter()
            .map(|id| store.pack_len(id).unwrap().unwrap())
            .sum();

        // Drop the second and the fifth message.
        let dead = [infos[1].hash, infos[4].hash];
        let mut rewritten = Vec::new();
        let report = store
            .compact(&|record| dead.contains(&record.hash), &mut |pack| {
                rewritten.push(pack.clone());
                true
            })
            .unwrap();

        assert_eq!(report.records_removed, 2);
        assert_eq!(report.packs_rewritten, rewritten.len() as u64);
        assert!(report.bytes_reclaimed >= 300);
        let size_after: u64 = store
            .pack_ids()
            .unwrap()
            .into_iter()
            .map(|id| store.pack_len(id).unwrap().unwrap())
            .sum();
        assert_eq!(size_before - size_after, report.bytes_reclaimed);

        // Every kept record reads back at the place the callback reported.
        let mut new_place = std::collections::HashMap::new();
        for pack in &rewritten {
            for (old, offset) in &pack.moved {
                new_place.insert(
                    old.location,
                    RecordLocation {
                        pack_id: pack.pack_id,
                        offset: *offset,
                    },
                );
            }
        }
        for (index, info) in infos.iter().enumerate() {
            let place = new_place
                .get(&info.location)
                .copied()
                .unwrap_or(info.location);
            if dead.contains(&info.hash) {
                assert!(!new_place.contains_key(&info.location));
            } else {
                assert_eq!(store.read(place).unwrap().data, bodies[index]);
            }
        }
        let journal_place = new_place
            .get(&journal.location)
            .copied()
            .unwrap_or(journal.location);
        assert_eq!(store.read(journal_place).unwrap().data, b"{\"keep\":true}");

        // Nothing of the dropped records is left, and the store still works.
        let report = store.verify().unwrap();
        assert!(report.is_ok());
        assert_eq!(report.records, 5);
        for pack_id in store.pack_ids().unwrap() {
            for record in store.scan(pack_id).unwrap() {
                assert!(!dead.contains(&record.unwrap().hash));
            }
        }
        let after = store
            .append(RecordKind::Message, b"after compaction")
            .unwrap();
        assert_eq!(
            store.read(after.location).unwrap().data,
            b"after compaction"
        );
        assert!(store.verify().unwrap().is_ok());
        assert!(!dir.path().read_dir().unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));

        // With nothing to drop, nothing is touched.
        let idle = store.compact(&|_| false, &mut |_| true).unwrap();
        assert_eq!(idle, CompactReport::default());
    }

    #[test]
    fn a_read_only_store_refuses_to_append_and_leaves_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PackStore::open(dir.path(), PackOptions::default()).unwrap();
        store.append(RecordKind::Message, MESSAGE).unwrap();
        drop(store);

        let path = pack_file(dir.path(), 1);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[0u8; 50]).unwrap();
        drop(file);
        let len = fs::metadata(&path).unwrap().len();

        let mut store = PackStore::open_read_only(dir.path()).unwrap();
        assert!(matches!(
            store.append(RecordKind::Message, b"x"),
            Err(PackError::ReadOnly)
        ));
        assert_eq!(fs::metadata(&path).unwrap().len(), len);
        assert_eq!(store.verify().unwrap().problems.len(), 1);
    }

    #[test]
    fn a_file_that_is_not_a_pack_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(pack_file(dir.path(), 1), b"definitely not a pack file").unwrap();

        assert!(matches!(
            PackStore::open(dir.path(), PackOptions::default()),
            Err(PackError::BadFileHeader { .. })
        ));
    }

    #[test]
    fn opening_a_missing_directory_read_only_fails() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            PackStore::open_read_only(dir.path().join("missing")),
            Err(PackError::Io { .. })
        ));
    }
}
