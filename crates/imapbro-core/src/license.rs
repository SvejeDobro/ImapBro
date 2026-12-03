//! The two editions of the program, Home and Pro, and what tells them apart.
//!
//! ImapBro Home needs no key and asks nobody anything: it archives up to
//! [`HOME_MAILBOXES`] mailboxes on a computer. ImapBro Pro is a key bought
//! at the shop (Dodo Payments) and activated on this computer; it lifts the
//! limit. The shop is asked when a key is activated, when it is removed, and
//! about once a week whether it still stands. Only its plain "not valid"
//! takes Pro away: a network that is down, or a shop that answers anything
//! else, changes nothing.
//!
//! Mail is never held back. Reading, searching, exporting and restoring do
//! not ask this module anything; only adding a mailbox and archiving from
//! one do.
//!
//! The key and its activation are kept in the system's credential store.
//! Which mailboxes this computer archives is kept beside the app's settings
//! ([`Places`]), because the limit is the computer's and not an archive's.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::archive::Account;
use crate::credentials::{self, CredentialError};

/// How many mailboxes ImapBro Home archives on one computer.
pub const HOME_MAILBOXES: usize = 4;

/// How often the shop is asked whether an activated key still stands.
pub const CHECK_EVERY_SECONDS: i64 = 7 * 24 * 60 * 60;

/// How long a check that got no answer is left alone before the shop is
/// asked again: a shop that cannot be reached must not hold up every sync.
const ASK_AGAIN_AFTER_SECONDS: i64 = 6 * 60 * 60;

/// What this computer is called at the shop. The same for every computer:
/// its real name is nobody's business.
const DEVICE: &str = "ImapBro";

/// The shop's address for real purchases.
#[cfg(not(feature = "test-hooks"))]
const SHOP: &str = "https://live.dodopayments.com";

/// The id of ImapBro Pro at the shop. A key for anything else the same shop
/// sells is refused. Empty until the product is on sale: a program built
/// with it empty cannot activate a key.
#[cfg(not(feature = "test-hooks"))]
const PRODUCT: &str = "";

const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ANSWER: u64 = 64 * 1024;

/// The file beside the app's settings that lists this computer's mailboxes.
const PLACES_FILE: &str = "mailboxes.json";

#[derive(Debug, thiserror::Error)]
pub enum LicenseError {
    #[error("this build of the program cannot activate a license")]
    NoShop,
    #[error("no license key was given")]
    NoKey,
    #[error("a license key is already active on this computer")]
    AlreadyActive,
    #[error("the license key is not known")]
    UnknownKey,
    #[error("the license key is no longer active")]
    Inactive,
    #[error("the license key is already active on as many computers as it allows")]
    TooManyComputers,
    #[error("the license key is for another product")]
    OtherProduct,
    #[error("the license server could not be reached: {0}")]
    Unreachable(String),
    #[error("the license server gave an answer that was not expected: {0}")]
    Refused(String),
    #[error(transparent)]
    Store(#[from] CredentialError),
}

pub type Result<T> = std::result::Result<T, LicenseError>;

/// Where keys are activated and which product they must be for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shop {
    base: String,
    product: String,
}

struct Answer {
    status: u16,
    body: String,
}

impl Answer {
    /// The shop's own word for what went wrong, if the body has one.
    fn code(&self) -> String {
        #[derive(Deserialize)]
        struct Problem {
            code: Option<String>,
        }
        serde_json::from_str::<Problem>(&self.body)
            .ok()
            .and_then(|problem| problem.code)
            .unwrap_or_default()
    }

    fn unexpected(&self) -> LicenseError {
        let code = self.code();
        LicenseError::Refused(if code.is_empty() {
            format!("HTTP {}", self.status)
        } else {
            format!("HTTP {} {code}", self.status)
        })
    }
}

impl Shop {
    /// The shop this program buys from, if it was built with one.
    ///
    /// A build with the test hooks never talks to the real shop: it goes
    /// where `IMAPBRO_TEST_SHOP` says, for the product
    /// `IMAPBRO_TEST_SHOP_PRODUCT` names, or nowhere.
    pub fn ours() -> Option<Self> {
        #[cfg(feature = "test-hooks")]
        {
            let base = std::env::var("IMAPBRO_TEST_SHOP").ok()?;
            let product = std::env::var("IMAPBRO_TEST_SHOP_PRODUCT").ok()?;
            Some(Self {
                base: base.trim().trim_end_matches('/').to_owned(),
                product: product.trim().to_owned(),
            })
        }
        #[cfg(not(feature = "test-hooks"))]
        {
            (!PRODUCT.is_empty()).then(|| Self {
                base: SHOP.to_owned(),
                product: PRODUCT.to_owned(),
            })
        }
    }

    /// A shop at an address of the caller's choosing, for tests.
    #[cfg(test)]
    fn at(base: &str, product: &str) -> Self {
        Self {
            base: base.to_owned(),
            product: product.to_owned(),
        }
    }

    fn post(&self, path: &str, body: &serde_json::Value) -> Result<Answer> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_TIMEOUT))
            .max_redirects(0)
            // A refusal comes with a status of its own and a reason in the
            // body; both are read here.
            .http_status_as_error(false)
            .build()
            .into();
        // The error's text is kept, never the request: that holds the key.
        let mut response = agent
            .post(format!("{}/{path}", self.base))
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(|error| LicenseError::Unreachable(error.to_string()))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER)
            .read_to_string()
            .map_err(|error| LicenseError::Unreachable(error.to_string()))?;
        Ok(Answer { status, body })
    }

    /// Activates `key` for this computer and returns the activation's id.
    fn activate(&self, key: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Product {
            product_id: String,
        }
        #[derive(Deserialize)]
        struct Activation {
            id: String,
            product: Product,
        }
        let answer = self.post(
            "licenses/activate",
            &serde_json::json!({ "license_key": key, "name": DEVICE }),
        )?;
        match answer.status {
            200 | 201 => {
                let activation: Activation =
                    serde_json::from_str(&answer.body).map_err(|_| answer.unexpected())?;
                if activation.product.product_id != self.product {
                    // The key is good, but for something else: give its
                    // place back and take nothing.
                    let _ = self.deactivate(key, &activation.id);
                    return Err(LicenseError::OtherProduct);
                }
                Ok(activation.id)
            }
            404 => Err(LicenseError::UnknownKey),
            403 => Err(LicenseError::Inactive),
            422 if answer.code() == "LICENSE_KEY_LIMIT_REACHED" => {
                Err(LicenseError::TooManyComputers)
            }
            _ => Err(answer.unexpected()),
        }
    }

    /// Whether the shop says that `key` stands as activated here. An error
    /// is no answer: it says nothing about the key.
    fn validate(&self, key: &str, activation: &str) -> Result<bool> {
        #[derive(Deserialize)]
        struct Validity {
            valid: bool,
        }
        let answer = self.post(
            "licenses/validate",
            &serde_json::json!({ "license_key": key, "license_key_instance_id": activation }),
        )?;
        if answer.status != 200 {
            return Err(answer.unexpected());
        }
        serde_json::from_str::<Validity>(&answer.body)
            .map(|validity| validity.valid)
            .map_err(|_| answer.unexpected())
    }

    /// Gives the activation back, so that the key can be used on another
    /// computer. One the shop no longer knows is given back already.
    fn deactivate(&self, key: &str, activation: &str) -> Result<()> {
        let answer = self.post(
            "licenses/deactivate",
            &serde_json::json!({ "license_key": key, "license_key_instance_id": activation }),
        )?;
        match answer.status {
            200 | 403 | 404 => Ok(()),
            _ => Err(answer.unexpected()),
        }
    }
}

/// What the credential store holds about the license. Not `Debug`: the key
/// must not reach a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    key: String,
    /// The activation's id at the shop; `None` once the shop has said the
    /// key no longer stands.
    #[serde(default)]
    activation: Option<String>,
    #[serde(default)]
    activated_at: i64,
    /// When the shop last said the key stands.
    #[serde(default)]
    checked_at: i64,
    /// When the shop said it does not.
    #[serde(default)]
    lapsed_at: Option<i64>,
    /// When the shop was last asked by the clock, answered or not.
    #[serde(default)]
    asked_at: i64,
}

impl Kept {
    fn load() -> Result<Option<Self>> {
        // An entry that cannot be read as ours is as good as none.
        Ok(credentials::load_license()?.and_then(|json| serde_json::from_str(&json).ok()))
    }

    fn store(&self) -> Result<()> {
        let json = serde_json::to_string(self).expect("a license is plain text");
        Ok(credentials::store_license(&json)?)
    }

    fn state(&self) -> State {
        let key_end = key_end(&self.key);
        match (&self.activation, self.lapsed_at) {
            (Some(_), _) => State::Pro {
                key_end,
                activated_at: self.activated_at,
                checked_at: self.checked_at,
            },
            (None, at) => State::Lapsed {
                key_end,
                at: at.unwrap_or(self.checked_at),
            },
        }
    }
}

/// The last few characters of a key: enough to tell which key it is, not
/// enough to use it.
fn key_end(key: &str) -> String {
    let characters: Vec<char> = key.chars().collect();
    characters[characters.len().saturating_sub(4)..]
        .iter()
        .collect()
}

/// Which edition this computer runs, as far as the program knows without
/// asking anyone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// No key: ImapBro Home.
    Home,
    /// A key is active here: ImapBro Pro.
    Pro {
        key_end: String,
        activated_at: i64,
        checked_at: i64,
    },
    /// A key was active here and the shop has since said that it is not:
    /// ImapBro Home, with a reason to tell the user.
    Lapsed { key_end: String, at: i64 },
}

impl State {
    pub fn is_pro(&self) -> bool {
        matches!(self, Self::Pro { .. })
    }
}

/// The edition of this computer. A credential store that cannot be read
/// counts as no key.
pub fn state() -> State {
    match Kept::load() {
        Ok(Some(kept)) => kept.state(),
        Ok(None) | Err(_) => State::Home,
    }
}

/// Activates `key` on this computer.
pub fn activate(key: &str, now: i64) -> Result<State> {
    activate_at(Shop::ours().as_ref(), key, now)
}

fn activate_at(shop: Option<&Shop>, key: &str, now: i64) -> Result<State> {
    let shop = shop.ok_or(LicenseError::NoShop)?;
    let key = key.trim();
    if key.is_empty() {
        return Err(LicenseError::NoKey);
    }
    if Kept::load()?.is_some_and(|kept| kept.activation.is_some()) {
        return Err(LicenseError::AlreadyActive);
    }
    let activation = shop.activate(key)?;
    let kept = Kept {
        key: key.to_owned(),
        activation: Some(activation.clone()),
        activated_at: now,
        checked_at: now,
        lapsed_at: None,
        asked_at: 0,
    };
    if let Err(error) = kept.store() {
        // Nothing here remembers the activation: give its place back.
        let _ = shop.deactivate(key, &activation);
        return Err(error);
    }
    Ok(kept.state())
}

/// Asks the shop now whether the key still stands, and remembers the
/// answer. Without a key active there is nothing to ask.
pub fn check(now: i64) -> Result<State> {
    check_at(Shop::ours().as_ref(), now)
}

fn check_at(shop: Option<&Shop>, now: i64) -> Result<State> {
    let Some(mut kept) = Kept::load()? else {
        return Ok(State::Home);
    };
    let Some(activation) = kept.activation.clone() else {
        return Ok(kept.state());
    };
    let shop = shop.ok_or(LicenseError::NoShop)?;
    if shop.validate(&kept.key, &activation)? {
        kept.checked_at = now;
    } else {
        kept.activation = None;
        kept.lapsed_at = Some(now);
    }
    kept.store()?;
    Ok(kept.state())
}

/// Whether a key checked at `checked_at` is due for another check.
fn due(checked_at: i64, now: i64) -> bool {
    // A check that lies in the future means the clock was set back: ask.
    now - checked_at >= CHECK_EVERY_SECONDS || checked_at > now + 24 * 60 * 60
}

/// Asks the shop if a week has passed since it last confirmed the key, and
/// returns the edition either way. A shop that cannot be reached leaves
/// things as they are, and is asked again some hours later.
pub fn check_if_due(now: i64) -> State {
    // A test's clock: this many days later than it is.
    #[cfg(feature = "test-hooks")]
    let now = now
        + std::env::var("IMAPBRO_TEST_LICENSE_DAYS")
            .ok()
            .and_then(|days| days.parse::<i64>().ok())
            .unwrap_or(0)
            * 24
            * 60
            * 60;
    match state() {
        State::Pro { checked_at, .. } if due(checked_at, now) => {
            if let Ok(Some(mut kept)) = Kept::load() {
                if (now - kept.asked_at).abs() < ASK_AGAIN_AFTER_SECONDS {
                    return kept.state();
                }
                kept.asked_at = now;
                let _ = kept.store();
            }
            check(now).unwrap_or_else(|_| state())
        }
        state => state,
    }
}

/// Takes the license off this computer and gives its activation back to
/// the shop, so that the key can be activated elsewhere. If the shop cannot
/// be told, nothing is removed.
pub fn deactivate() -> Result<()> {
    deactivate_at(Shop::ours().as_ref())
}

fn deactivate_at(shop: Option<&Shop>) -> Result<()> {
    let Some(kept) = Kept::load()? else {
        return Ok(());
    };
    if let (Some(activation), Some(shop)) = (&kept.activation, shop) {
        shop.deactivate(&kept.key, activation)?;
    }
    Ok(credentials::delete_license()?)
}

/// The folder the app's settings are in, where the list of mailboxes is.
fn state_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("IMAPBRO_SETTINGS") {
        let path = PathBuf::from(path);
        return path.parent().map(PathBuf::from).unwrap_or(path);
    }
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("ImapBro")
}

/// What a mailbox is known by here: its user name at its server, in small
/// letters. The port and the account's name are not part of it.
pub fn mailbox(host: &str, username: &str) -> String {
    format!(
        "{}@{}",
        username.trim().to_lowercase(),
        host.trim().trim_end_matches('.').to_lowercase()
    )
}

/// An archive's directory as the list of mailboxes writes it.
fn archive_key(dir: &Path) -> String {
    let absolute = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    absolute
        .components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .into_owned()
}

fn same_archive(one: &str, other: &str) -> bool {
    if cfg!(windows) {
        one.to_lowercase() == other.to_lowercase()
    } else {
        one == other
    }
}

/// A mailbox this computer archives, and the archives it is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub mailbox: String,
    pub archives: Vec<String>,
}

impl Held {
    /// The mailbox's user name and its server, apart.
    pub fn parts(&self) -> (&str, &str) {
        self.mailbox
            .rsplit_once('@')
            .unwrap_or((self.mailbox.as_str(), ""))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Ledger {
    /// In the order the mailboxes came to this computer.
    #[serde(default)]
    mailboxes: Vec<Held>,
}

impl Ledger {
    fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(PLACES_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Writes the list in one step, so that it is always whole. Failing to
    /// loses only the memory of other archives.
    fn save(&self, dir: &Path) {
        let Ok(json) = serde_json::to_vec_pretty(self) else {
            return;
        };
        let _ = std::fs::create_dir_all(dir);
        let fresh = dir.join(format!("{PLACES_FILE}.{}", std::process::id()));
        if std::fs::write(&fresh, json).is_ok()
            && std::fs::rename(&fresh, dir.join(PLACES_FILE)).is_err()
        {
            let _ = std::fs::remove_file(&fresh);
        }
    }

    /// Brings the list in step with one archive: `mailboxes` are the ones
    /// it holds now, in the order they were added to it. A mailbox no
    /// archive holds any more leaves the list, and so does an archive that
    /// `exists` no longer finds. A mailbox new to the list goes to its end.
    fn note(&mut self, archive: &str, mailboxes: &[String], exists: &dyn Fn(&str) -> bool) {
        for held in &mut self.mailboxes {
            held.archives.retain(|known| !same_archive(known, archive));
            if mailboxes.contains(&held.mailbox) {
                held.archives.push(archive.to_owned());
            }
            held.archives
                .retain(|known| same_archive(known, archive) || exists(known));
        }
        self.mailboxes.retain(|held| !held.archives.is_empty());
        for mailbox in mailboxes {
            if !self.mailboxes.iter().any(|held| &held.mailbox == mailbox) {
                self.mailboxes.push(Held {
                    mailbox: mailbox.clone(),
                    archives: vec![archive.to_owned()],
                });
            }
        }
    }
}

/// The mailboxes this computer archives and whether there is room for
/// another: what ImapBro Home is limited by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    pro: bool,
    held: Vec<Held>,
}

/// Reads the list of this computer's mailboxes, brings it in step with the
/// archive at `archive`, whose accounts are `accounts`, and says who has a
/// place. Call it again after an account is added, changed or removed.
pub fn places(archive: &Path, accounts: &[Account]) -> Places {
    places_in(&state_dir(), state().is_pro(), archive, accounts)
}

/// The list as it was last written, without looking at any archive.
pub fn known_places() -> Places {
    Places {
        pro: state().is_pro(),
        held: Ledger::load(&state_dir()).mailboxes,
    }
}

fn places_in(dir: &Path, pro: bool, archive: &Path, accounts: &[Account]) -> Places {
    let mut mailboxes: Vec<String> = Vec::new();
    for account in accounts.iter().filter(|account| !account.is_local()) {
        let mailbox = mailbox(&account.host, &account.username);
        if !mailboxes.contains(&mailbox) {
            mailboxes.push(mailbox);
        }
    }
    let known = Ledger::load(dir);
    let mut ledger = known.clone();
    ledger.note(&archive_key(archive), &mailboxes, &|other| {
        Path::new(other).join("archive.db").is_file()
    });
    if ledger != known {
        ledger.save(dir);
    }
    Places {
        pro,
        held: ledger.mailboxes,
    }
}

impl Places {
    pub fn is_pro(&self) -> bool {
        self.pro
    }

    fn position(&self, mailbox: &str) -> Option<usize> {
        self.held.iter().position(|held| held.mailbox == mailbox)
    }

    /// Whether mail is archived from `account`: always with Pro, and with
    /// Home if it is one of the first [`HOME_MAILBOXES`] of this computer.
    pub fn archives(&self, account: &Account) -> bool {
        self.pro
            || account.is_local()
            || self
                .position(&mailbox(&account.host, &account.username))
                .is_some_and(|position| position < HOME_MAILBOXES)
    }

    /// Whether the mailbox of `username` at `host` can be added to an
    /// archive and archived from: it has a place already, or one is free.
    pub fn room_for(&self, host: &str, username: &str) -> bool {
        self.pro
            || match self.position(&mailbox(host, username)) {
                Some(position) => position < HOME_MAILBOXES,
                None => self.held.len() < HOME_MAILBOXES,
            }
    }

    /// The mailboxes that have the places of ImapBro Home, in order.
    pub fn holders(&self) -> &[Held] {
        &self.held[..self.held.len().min(HOME_MAILBOXES)]
    }

    /// How many mailboxes this computer has in its archives, with or
    /// without a place.
    pub fn mailboxes(&self) -> usize {
        self.held.len()
    }

    /// Every mailbox of this computer's archives, those with a place first.
    pub fn all(&self) -> &[Held] {
        &self.held
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::archive::{AuthKind, Security};

    fn account(id: i64, host: &str, username: &str) -> Account {
        Account {
            id,
            name: username.to_owned(),
            host: host.to_owned(),
            port: 993,
            username: username.to_owned(),
            security: Security::Tls,
            auth: if host.is_empty() {
                AuthKind::Local
            } else {
                AuthKind::Password
            },
            certificate_pin: None,
            created_at: 0,
        }
    }

    fn names(count: usize) -> Vec<String> {
        (1..=count).map(|number| format!("m{number}@x")).collect()
    }

    #[test]
    fn a_mailbox_is_known_by_user_and_server_whatever_the_letters() {
        assert_eq!(
            mailbox(" Mail.Example.COM. ", "Ana@Example.com"),
            "ana@example.com@mail.example.com"
        );
    }

    #[test]
    fn a_listed_mailbox_gives_its_user_and_its_server() {
        let held = Held {
            mailbox: mailbox("mail.example.com", "ana@example.com"),
            archives: Vec::new(),
        };
        assert_eq!(held.parts(), ("ana@example.com", "mail.example.com"));
    }

    #[test]
    fn the_list_follows_what_the_archives_hold() {
        let everything = |_: &str| true;
        let mut ledger = Ledger::default();
        ledger.note("A", &names(3), &everything);
        ledger.note("B", &["m2@x".to_owned(), "other@x".to_owned()], &everything);
        let listed: Vec<&str> = ledger
            .mailboxes
            .iter()
            .map(|held| held.mailbox.as_str())
            .collect();
        // One mailbox in two archives is one mailbox.
        assert_eq!(listed, ["m1@x", "m2@x", "m3@x", "other@x"]);
        assert_eq!(ledger.mailboxes[1].archives, ["A", "B"]);

        // Removed from one archive it stays for the other; removed from
        // both it is gone and those behind it move up.
        ledger.note("A", &["m3@x".to_owned()], &everything);
        let listed: Vec<&str> = ledger
            .mailboxes
            .iter()
            .map(|held| held.mailbox.as_str())
            .collect();
        assert_eq!(listed, ["m2@x", "m3@x", "other@x"]);
        assert_eq!(ledger.mailboxes[0].archives, ["B"]);

        // An archive that is no longer on the disk gives its places back.
        ledger.note("A", &["m3@x".to_owned()], &|archive| archive != "B");
        assert_eq!(ledger.mailboxes.len(), 1);
        assert_eq!(ledger.mailboxes[0].mailbox, "m3@x");
    }

    #[test]
    fn a_moved_archive_keeps_its_places() {
        let mut ledger = Ledger::default();
        ledger.note("old", &names(2), &|_| true);
        ledger.note("elsewhere", &["z@x".to_owned()], &|_| true);
        // The archive is now at "new" and "old" is gone.
        ledger.note("new", &names(2), &|archive| archive != "old");
        let listed: Vec<&str> = ledger
            .mailboxes
            .iter()
            .map(|held| held.mailbox.as_str())
            .collect();
        assert_eq!(listed, ["m1@x", "m2@x", "z@x"]);
        assert_eq!(ledger.mailboxes[0].archives, ["new"]);
    }

    #[test]
    fn home_archives_the_first_four_and_pro_all() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive");
        let mut accounts: Vec<Account> = (1..=5)
            .map(|id| account(id, "mail.example.com", &format!("user{id}")))
            .collect();
        accounts.push(account(6, "", ""));

        let home = places_in(dir.path(), false, &archive, &accounts);
        assert_eq!(home.mailboxes(), 5);
        assert_eq!(home.holders().len(), HOME_MAILBOXES);
        let archived: Vec<bool> = accounts.iter().map(|one| home.archives(one)).collect();
        // The fifth waits; imported mail is never counted.
        assert_eq!(archived, [true, true, true, true, false, true]);
        assert!(home.room_for("MAIL.example.com", "USER2"));
        assert!(!home.room_for("mail.example.com", "user5"));
        assert!(!home.room_for("mail.example.com", "somebody-new"));

        let pro = places_in(dir.path(), true, &archive, &accounts);
        assert!(accounts.iter().all(|one| pro.archives(one)));
        assert!(pro.room_for("mail.example.com", "somebody-new"));

        // With one of the four removed, the fifth moves up and nothing
        // more fits; with two removed there is room for one.
        accounts.remove(0);
        let home = places_in(dir.path(), false, &archive, &accounts);
        assert!(accounts.iter().all(|one| home.archives(one)));
        assert!(!home.room_for("mail.example.com", "somebody-new"));
        accounts.remove(0);
        let home = places_in(dir.path(), false, &archive, &accounts);
        assert!(home.room_for("mail.example.com", "somebody-new"));
    }

    #[test]
    fn places_are_the_computers_not_the_archives() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        for archive in [&first, &second] {
            std::fs::create_dir_all(archive).unwrap();
            std::fs::write(archive.join("archive.db"), b"").unwrap();
        }
        let three: Vec<Account> = (1..=3)
            .map(|id| account(id, "mail.example.com", &format!("user{id}")))
            .collect();
        places_in(dir.path(), false, &first, &three);

        let other = [
            account(1, "mail.example.com", "user1"),
            account(2, "imap.example.org", "second"),
        ];
        let home = places_in(dir.path(), false, &second, &other);
        // user1 is in both archives and counts once: four in all.
        assert_eq!(home.mailboxes(), 4);
        assert!(other.iter().all(|one| home.archives(one)));
        assert!(!home.room_for("imap.example.org", "third"));

        // The first archive is deleted from the disk: its places are free.
        std::fs::remove_dir_all(&first).unwrap();
        let home = places_in(dir.path(), false, &second, &other);
        assert_eq!(home.mailboxes(), 2);
        assert!(home.room_for("imap.example.org", "third"));
    }

    #[test]
    fn a_check_is_due_after_a_week_or_when_the_clock_went_back() {
        let then = 1_800_000_000;
        assert!(!due(then, then));
        assert!(!due(then, then + CHECK_EVERY_SECONDS - 1));
        assert!(due(then, then + CHECK_EVERY_SECONDS));
        assert!(!due(then, then - 3600));
        assert!(due(then, then - 3 * 24 * 60 * 60));
    }

    #[test]
    fn a_key_shows_only_its_end() {
        assert_eq!(key_end("83bce1c3-0000-4000-8000-00000000abcd"), "abcd");
        assert_eq!(key_end("ab"), "ab");
    }

    /// A shop of one answer: it takes requests on this machine, remembers
    /// what it was sent and answers each with the next of `answers`.
    fn shop_answering(answers: Vec<(u16, &'static str)>) -> (Shop, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let heard = asked.clone();
        std::thread::spawn(move || {
            for (status, body) in answers {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let mut sent = vec![0; length];
                reader.read_exact(&mut sent).unwrap();
                heard.lock().unwrap().push(format!(
                    "{} {}",
                    request.split(' ').nth(1).unwrap_or_default(),
                    String::from_utf8_lossy(&sent)
                ));
                let mut stream = reader.into_inner();
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (Shop::at(&format!("http://{address}"), "pdt_ours"), asked)
    }

    #[test]
    fn the_shops_answers_to_an_activation_are_told_apart() {
        let (shop, asked) = shop_answering(vec![
            (
                201,
                r#"{"id":"lki_1","product":{"product_id":"pdt_ours","name":"Pro"},"customer":{"email":"x"}}"#,
            ),
            (404, r#"{"code":"NOT_FOUND","message":"no"}"#),
            (403, r#"{"code":"INACTIVE_LICENSE_KEY","message":"no"}"#),
            (
                422,
                r#"{"code":"LICENSE_KEY_LIMIT_REACHED","message":"no"}"#,
            ),
            (422, r#"{"code":"INVALID_REQUEST_BODY","message":"no"}"#),
            (500, "oops"),
        ]);
        assert_eq!(shop.activate("key-1").unwrap(), "lki_1");
        assert!(matches!(shop.activate("k"), Err(LicenseError::UnknownKey)));
        assert!(matches!(shop.activate("k"), Err(LicenseError::Inactive)));
        assert!(matches!(
            shop.activate("k"),
            Err(LicenseError::TooManyComputers)
        ));
        assert!(matches!(shop.activate("k"), Err(LicenseError::Refused(_))));
        assert!(matches!(shop.activate("k"), Err(LicenseError::Refused(_))));
        let asked = asked.lock().unwrap();
        // What is sent: the key and a name that says nothing of the computer.
        assert_eq!(
            asked[0],
            r#"/licenses/activate {"license_key":"key-1","name":"ImapBro"}"#
        );
    }

    #[test]
    fn a_key_for_another_product_is_given_back_at_once() {
        let (shop, asked) = shop_answering(vec![
            (
                201,
                r#"{"id":"lki_9","product":{"product_id":"pdt_other","name":"Else"}}"#,
            ),
            (200, ""),
        ]);
        assert!(matches!(
            shop.activate("key-2"),
            Err(LicenseError::OtherProduct)
        ));
        assert_eq!(
            asked.lock().unwrap()[1],
            r#"/licenses/deactivate {"license_key":"key-2","license_key_instance_id":"lki_9"}"#
        );
    }

    #[test]
    fn only_a_plain_answer_says_whether_a_key_stands() {
        let (shop, _) = shop_answering(vec![
            (200, r#"{"valid":true}"#),
            (200, r#"{"valid":false}"#),
            (500, r#"{"valid":false}"#),
            (200, "<html>maintenance</html>"),
        ]);
        assert!(shop.validate("k", "lki_1").unwrap());
        assert!(!shop.validate("k", "lki_1").unwrap());
        assert!(matches!(
            shop.validate("k", "lki_1"),
            Err(LicenseError::Refused(_))
        ));
        assert!(matches!(
            shop.validate("k", "lki_1"),
            Err(LicenseError::Refused(_))
        ));
        // Nobody listens there any more.
        assert!(matches!(
            shop.validate("k", "lki_1"),
            Err(LicenseError::Unreachable(_))
        ));
    }
}
