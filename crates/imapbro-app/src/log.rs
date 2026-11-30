//! The app's own log: a text file beside its settings, for finding out
//! afterwards what went wrong. It gets a line when the app starts and
//! closes, a line for how every job ended, every problem a job reported, as
//! the window showed it, and what a panic said, with where it came from.
//!
//! It never holds a message, a password or a token. It does hold what an
//! error holds: account names, folder names, server names, a server's own
//! words. It stays on this computer; nothing sends it anywhere.
//!
//! Times are UTC, so that a log read elsewhere means the same.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::settings;

const FILE: &str = "imapbro.log";
/// The log before this one; a log that has grown past [`MAX_BYTES`] becomes
/// it, so the two together never take more than twice that.
const OLDER: &str = "imapbro.1.log";
/// Left by a panic, for the next start to find.
const CRASHED: &str = "crashed.txt";
const MAX_BYTES: u64 = 1024 * 1024;

/// One writer at a time, whichever thread it is on.
static WRITING: Mutex<()> = Mutex::new(());

pub fn dir() -> PathBuf {
    settings::dir().join("logs")
}

pub fn file() -> PathBuf {
    dir().join(FILE)
}

/// Something that happened, as it should.
pub fn note(what: &str, text: &str) {
    write("info ", what, text);
}

/// Something that went wrong.
pub fn problem(what: &str, text: &str) {
    write("ERROR", what, text);
}

fn write(kind: &str, what: &str, text: &str) {
    // A log that cannot be written is no reason to stop anything.
    let _guard = WRITING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(FILE);
    if std::fs::metadata(&path).is_ok_and(|file| file.len() > MAX_BYTES) {
        let _ = std::fs::rename(&path, dir.join(OLDER));
    }
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M:%SZ");
    // What follows the first line of a text is set in, to stay one entry.
    let text = text.trim_end().replace('\n', "\n    ");
    let _ = writeln!(file, "{now}  {kind}  {what}: {text}");
}

/// Begins the log of this run and sees to it that a panic is written down
/// before the program goes.
pub fn start() {
    note(
        "app",
        &format!(
            "started, version {}, {} {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    );
    let earlier = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let trace = std::backtrace::Backtrace::force_capture();
        write("PANIC", "app", &format!("{panic}\n{trace}"));
        let _ = std::fs::write(dir().join(CRASHED), panic.to_string());
        earlier(panic);
    }));
}

/// Whether the run before this one ended in a panic. Asked once: the mark
/// is taken away.
pub fn crashed_last_time() -> bool {
    let mark = dir().join(CRASHED);
    let crashed = mark.exists();
    if crashed {
        let _ = std::fs::remove_file(mark);
    }
    crashed
}
