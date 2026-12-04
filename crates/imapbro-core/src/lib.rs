//! ImapBro core.
//!
//! Everything that touches the archive lives here: storage, sync, search and
//! restore. The crate has no UI dependencies; the CLI and the desktop app are
//! thin front ends over it.

pub mod archive;
pub mod credentials;
mod hash;
pub mod imap;
pub mod mailcow;
pub mod message;
pub mod oauth;
pub mod pack;
pub mod restore;
pub mod search;
pub mod sync;
pub mod transfer;

pub use archive::Archive;
pub use hash::{ContentHash, ParseHashError};

/// An error and everything that caused it, on one line. An error that comes
/// from a disk with no room left says so in plain words at the end: what
/// the system and the database say of it is not what a person looks for.
pub fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    if disk_full(error) {
        text.push_str(" (the disk is full; free some space and try again)");
    }
    text
}

/// Whether an error, or anything that caused it, is a disk with no room
/// left: a write the system refused for that, or the database saying so.
pub fn disk_full(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = Some(error);
    while let Some(error) = cause {
        if let Some(io) = error.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
            )
        {
            return true;
        }
        if let Some(rusqlite::Error::SqliteFailure(failure, _)) =
            error.downcast_ref::<rusqlite::Error>()
            && failure.code == rusqlite::ErrorCode::DiskFull
        {
            return true;
        }
        cause = error.source();
    }
    false
}

/// Name of the directory, inside an archive directory, that holds pack files.
pub const PACKS_DIR: &str = "packs";
