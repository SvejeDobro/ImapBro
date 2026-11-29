//! ImapBro core.
//!
//! Everything that touches the archive lives here: storage, sync, search and
//! restore. The crate has no UI dependencies; the CLI and the desktop app are
//! thin front ends over it.

pub mod archive;
pub mod credentials;
mod hash;
pub mod imap;
pub mod message;
pub mod oauth;
pub mod pack;
pub mod restore;
pub mod search;
pub mod sync;
pub mod transfer;

pub use archive::Archive;
pub use hash::{ContentHash, ParseHashError};

/// An error and everything that caused it, on one line.
pub fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// Name of the directory, inside an archive directory, that holds pack files.
pub const PACKS_DIR: &str = "packs";
