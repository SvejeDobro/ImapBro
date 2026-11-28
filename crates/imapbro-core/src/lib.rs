//! ImapBro core.
//!
//! Everything that touches the archive lives here: storage, sync, search and
//! restore. The crate has no UI dependencies; the CLI and the desktop app are
//! thin front ends over it.

mod hash;
pub mod pack;

pub use hash::ContentHash;

/// Name of the directory, inside an archive directory, that holds pack files.
pub const PACKS_DIR: &str = "packs";
