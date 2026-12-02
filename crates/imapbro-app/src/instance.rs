//! A second start of the app brings the window of the first back, instead
//! of opening another: the first may be minimized, or away in the
//! notification area where it is easily forgotten.
//!
//! Only a start that asks for nothing does so, as the Start menu's and the
//! shortcut's do. A start that names an archive or anything else on the
//! command line opens a window of its own, as it always did.
//!
//! The app that runs listens on a port of this machine and writes the port
//! and a token to `running.json` beside the settings. A second start reads
//! that, asks, and ends if it is answered. A file left by an app that is
//! gone names a port nobody answers on with that token, and the start goes
//! on as the first. The one request there is brings the window up; nothing
//! else can be asked for.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::settings;
use crate::tray::{self, Asked};

const FILE: &str = "running.json";
/// Asks whether the app is there, and nothing else.
const PING: &str = "there?";
const HERE: &str = "here";
/// Asks for the window.
const SHOW: &str = "show";
const SHOWN: &str = "shown";

#[derive(Serialize, Deserialize)]
struct Running {
    port: u16,
    token: String,
    pid: u32,
}

/// The token of this app, once it is the one that answers.
static OWN: Mutex<Option<String>> = Mutex::new(None);

fn file() -> PathBuf {
    settings::dir().join(FILE)
}

fn running() -> Option<Running> {
    serde_json::from_str(&std::fs::read_to_string(file()).ok()?).ok()
}

/// Asks the app the file names for `what`, and says whether it gave
/// `answer`.
fn asked(running: &Running, what: &str, answer: &str) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, running.port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(500)) else {
        return false;
    };
    let wait = Some(Duration::from_secs(2));
    if stream.set_read_timeout(wait).is_err() || stream.set_write_timeout(wait).is_err() {
        return false;
    }
    if writeln!(stream, "{} {what}", running.token).is_err() {
        return false;
    }
    let mut line = String::new();
    let read = BufReader::new(stream.take(64)).read_line(&mut line);
    read.is_ok() && line.trim() == answer
}

/// Asks the app that is already running to bring its window up. `true` if
/// it said it would: this start then has nothing left to do.
pub fn hand_over() -> bool {
    let Some(running) = running() else {
        return false;
    };
    // Windows lets a program come to the front only if the one in front
    // allows it; this start is the one the user just asked for.
    #[cfg(windows)]
    let _ = winsafe::AllowSetForegroundWindow(Some(running.pid));
    asked(&running, SHOW, SHOWN)
}

/// Whether an app runs that answers second starts.
pub fn runs() -> bool {
    running().is_some_and(|running| asked(&running, PING, HERE))
}

/// Begins to answer second starts, unless an app that runs already does:
/// the first one stays the one that answers.
pub fn serve() {
    if runs() {
        return;
    }
    let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) else {
        return;
    };
    let Ok(address) = listener.local_addr() else {
        return;
    };
    // The standard library's hasher keys come from the system's source of
    // randomness.
    let random = || {
        use std::hash::{BuildHasher as _, Hasher as _};
        std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
    };
    let running = Running {
        port: address.port(),
        token: format!("{:016x}{:016x}", random(), random()),
        pid: std::process::id(),
    };
    let Ok(text) = serde_json::to_string(&running) else {
        return;
    };
    let _ = std::fs::create_dir_all(settings::dir());
    if std::fs::write(file(), text).is_err() {
        return;
    }
    if let Ok(mut own) = OWN.lock() {
        *own = Some(running.token.clone());
    }
    let token = running.token;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            answer(stream, &token);
        }
    });
}

fn answer(mut stream: TcpStream, token: &str) {
    let wait = Some(Duration::from_secs(2));
    if stream.set_read_timeout(wait).is_err() || stream.set_write_timeout(wait).is_err() {
        return;
    }
    let Ok(reader) = stream.try_clone() else {
        return;
    };
    let mut line = String::new();
    if BufReader::new(reader.take(128))
        .read_line(&mut line)
        .is_err()
    {
        return;
    }
    let Some(what) = line
        .trim()
        .strip_prefix(token)
        .and_then(|rest| rest.strip_prefix(' '))
    else {
        return;
    };
    let reply = match what {
        PING => HERE,
        SHOW => {
            tray::ask(Asked::Show);
            SHOWN
        }
        _ => return,
    };
    let _ = writeln!(stream, "{reply}");
}

/// Takes the file away when the app that answers closes.
pub fn leave() {
    let Ok(own) = OWN.lock() else {
        return;
    };
    if let Some(own) = own.as_ref()
        && running().is_some_and(|running| &running.token == own)
    {
        let _ = std::fs::remove_file(file());
    }
}
