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
pub mod pack;
pub mod restore;
pub mod search;
pub mod sync;

pub use archive::Archive;
pub use hash::{ContentHash, ParseHashError};

/// Name of the directory, inside an archive directory, that holds pack files.
pub const PACKS_DIR: &str = "packs";
