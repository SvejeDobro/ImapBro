//! Mailboxes of a mailcow server, found and opened with its API key.
//!
//! An administrator of a mailcow server has a key for its API. With it the
//! program lists the server's mailboxes and gives itself a way in to the
//! ones the administrator picks: an app password for IMAP only, made up
//! here and never shown, one for each mailbox. From there on the mailbox is
//! an ordinary IMAP account; the API takes no part in archiving it.
//!
//! The key opens the whole server, so it is used and forgotten: nothing in
//! this module keeps it, and no error or log carries it. Once the accounts
//! are added the key can make itself read-only ([`Server::make_read_only`]).
//!
//! mailcow answers a write with HTTP 200 whether it worked or not; what
//! happened is in the answer's `type`.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;

use crate::archive::Security;
use crate::imap::{self, Connection, ImapError, ServerFolder};

/// How long the server is waited for.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// No answer of the API is larger than this: a server with thousands of
/// mailboxes lists them in a few megabytes.
const MAX_ANSWER: u64 = 64 * 1024 * 1024;

/// How long a password made here is, in characters.
const PASSWORD_LENGTH: usize = 40;

#[derive(Debug, Error)]
pub enum MailcowError {
    #[error("no server address was given")]
    NoAddress,
    #[error("the address of a mailcow server begins with https://")]
    NotSecure,
    #[error("no API key was given")]
    NoKey,
    #[error("the server could not be reached: {0}")]
    Unreachable(String),
    #[error("the server does not accept the API key")]
    WrongKey,
    #[error("the API key may only read; this needs a key that may also write")]
    ReadOnly,
    #[error("the address does not answer as a mailcow server does ({0})")]
    NotMailcow(String),
    #[error("the server refused: {0}")]
    Refused(String),
    #[error("the API key is the server's own service key, which cannot be changed")]
    ServiceKey,
    #[error("the API key was not found among the server's keys, so nothing was changed")]
    KeyNotFound,
    #[error("the key was changed, but the server still lets it write")]
    StillWrites,
    #[error("no random bytes could be had from the system")]
    NoRandom,
}

pub type Result<T> = std::result::Result<T, MailcowError>;

/// A mailbox as the server lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mailbox {
    /// The whole address, which is also the IMAP user name.
    pub address: String,
    pub domain: String,
    /// The owner's name, if the server has one.
    pub name: String,
    pub active: bool,
    /// Whether the mailbox may be read over IMAP at all.
    pub imap: bool,
    pub messages: u64,
    pub bytes: u64,
}

/// An app password of a mailbox, as the server lists it. The password
/// itself is never given back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPassword {
    pub id: String,
    pub name: String,
}

/// What an API key may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    ReadOnly,
    ReadWrite,
}

/// What is known of the key in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rights {
    pub access: Access,
    /// The service key of the server's own configuration, which cannot be
    /// changed through the API.
    pub service: bool,
}

/// A mailcow server and the key to its API. Not `Debug`: the key must not
/// reach a log.
#[derive(Clone)]
pub struct Server {
    base: String,
    host: String,
    key: String,
}

struct Answer {
    status: u16,
    body: String,
}

/// A number the server may send as a number or as text.
fn number(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// A yes or no the server may send as 1, "1" or true.
fn yes(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(yes)) => *yes,
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0) != 0,
        Some(Value::String(text)) => matches!(text.trim(), "1" | "true"),
        _ => false,
    }
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

impl Answer {
    fn json(&self) -> Result<Value> {
        serde_json::from_str(&self.body)
            .map_err(|_| MailcowError::NotMailcow(format!("HTTP {}", self.status)))
    }

    /// What a write says of itself: mailcow answers with a list of
    /// `{type, msg}`, or with one such object, and with HTTP 200 either
    /// way. Anything but "success" throughout is a refusal.
    fn written(&self) -> Result<()> {
        #[derive(Deserialize)]
        struct Said {
            #[serde(rename = "type", default)]
            kind: String,
            #[serde(default)]
            msg: Value,
        }
        let said: Vec<Said> = match self.json()? {
            list @ Value::Array(_) => serde_json::from_value(list).unwrap_or_default(),
            one @ Value::Object(_) => serde_json::from_value(one).into_iter().collect(),
            _ => Vec::new(),
        };
        if said.is_empty() {
            return Err(MailcowError::Refused("an empty answer".to_owned()));
        }
        match said.iter().find(|said| said.kind != "success") {
            None => Ok(()),
            Some(said) => Err(MailcowError::Refused(match &said.msg {
                Value::String(text) => text.clone(),
                Value::Array(parts) => parts
                    .iter()
                    .map(|part| text(Some(part)))
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => said.kind.clone(),
            })),
        }
    }
}

impl Server {
    /// A server at `address` (`mail.example.com` or `https://mail.example.com`)
    /// with the key to its API. Nothing is asked of it yet.
    pub fn new(address: &str, key: &str) -> Result<Self> {
        let address = address.trim().trim_end_matches('/');
        let key = key.trim();
        if address.is_empty() {
            return Err(MailcowError::NoAddress);
        }
        if key.is_empty() {
            return Err(MailcowError::NoKey);
        }
        let base = if address.contains("://") {
            address.to_owned()
        } else {
            format!("https://{address}")
        };
        // The key opens the whole server: it never travels unencrypted. A
        // test's stand-in on this machine is the one exception.
        let plain_stand_in = cfg!(feature = "test-hooks") && base.starts_with("http://127.0.0.1:");
        if !base.starts_with("https://") && !plain_stand_in {
            return Err(MailcowError::NotSecure);
        }
        let host = base
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(&base)
            .split(['/', ':'])
            .next()
            .unwrap_or_default()
            .to_lowercase();
        if host.is_empty() {
            return Err(MailcowError::NoAddress);
        }
        Ok(Self {
            base,
            host,
            key: key.to_owned(),
        })
    }

    /// The server's name, which is where its mailboxes are read over IMAP
    /// unless the administrator says otherwise.
    pub fn host(&self) -> &str {
        &self.host
    }

    fn call(&self, path: &str, body: Option<&Value>) -> Result<Answer> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_TIMEOUT))
            .max_redirects(0)
            // A refusal has a status of its own and a reason in the body.
            .http_status_as_error(false)
            .build()
            .into();
        let address = format!("{}/api/v1/{path}", self.base);
        // The error's text is kept, never the request: that holds the key.
        let unreachable = |error: ureq::Error| MailcowError::Unreachable(error.to_string());
        let mut response = match body {
            None => agent
                .get(&address)
                .header("X-API-Key", &self.key)
                .call()
                .map_err(unreachable)?,
            Some(body) => agent
                .post(&address)
                .header("X-API-Key", &self.key)
                .header("Content-Type", "application/json")
                .send(body.to_string())
                .map_err(unreachable)?,
        };
        let writing = body.is_some();
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER)
            .read_to_string()
            .map_err(|error| MailcowError::Unreachable(error.to_string()))?;
        match status {
            401 => Err(MailcowError::WrongKey),
            // A key that may only read, asked to write.
            403 if writing => Err(MailcowError::ReadOnly),
            403 => Err(MailcowError::WrongKey),
            200..=299 => Ok(Answer { status, body }),
            _ => Err(MailcowError::NotMailcow(format!("HTTP {status}"))),
        }
    }

    fn read(&self, path: &str) -> Result<Value> {
        self.call(path, None)?.json()
    }

    fn write(&self, path: &str, body: &Value) -> Result<()> {
        self.call(path, Some(body))?.written()
    }

    /// The version the server says it is, which is also the proof that it
    /// is a mailcow server and that the key is good.
    pub fn version(&self) -> Result<String> {
        let version = text(self.read("get/status/version")?.get("version"));
        if version.is_empty() {
            return Err(MailcowError::NotMailcow("it names no version".to_owned()));
        }
        Ok(version)
    }

    /// Every mailbox of the server, by domain and then by address.
    pub fn mailboxes(&self) -> Result<Vec<Mailbox>> {
        // A server without mailboxes answers with an empty object.
        let listed = match self.read("get/mailbox/all")? {
            Value::Array(listed) => listed,
            Value::Object(nothing) if nothing.is_empty() => Vec::new(),
            _ => return Err(MailcowError::NotMailcow("no list of mailboxes".to_owned())),
        };
        let mut mailboxes: Vec<Mailbox> = listed
            .iter()
            .filter_map(|mailbox| {
                let address = text(mailbox.get("username")).to_lowercase();
                let (_, domain) = address.split_once('@')?;
                let attributes = mailbox.get("attributes");
                Some(Mailbox {
                    domain: domain.to_owned(),
                    name: text(mailbox.get("name")),
                    active: yes(mailbox.get("active")),
                    // A server too old to say is taken to allow it; the
                    // login that follows tells.
                    imap: attributes
                        .and_then(|attributes| attributes.get("imap_access"))
                        .is_none_or(|access| yes(Some(access))),
                    messages: number(mailbox.get("messages")),
                    bytes: number(mailbox.get("quota_used")),
                    address,
                })
            })
            .collect();
        mailboxes.sort_by(|a, b| (&a.domain, &a.address).cmp(&(&b.domain, &b.address)));
        Ok(mailboxes)
    }

    /// The app passwords of a mailbox.
    pub fn app_passwords(&self, mailbox: &str) -> Result<Vec<AppPassword>> {
        let listed = match self.read(&format!("get/app-passwd/all/{mailbox}"))? {
            Value::Array(listed) => listed,
            _ => Vec::new(),
        };
        Ok(listed
            .iter()
            .map(|password| AppPassword {
                id: text(password.get("id")),
                name: text(password.get("name")),
            })
            .filter(|password| !password.id.is_empty())
            .collect())
    }

    /// Gives `mailbox` an app password called `name` that is good for IMAP
    /// and nothing else, and returns it. One of that name that is there
    /// already is replaced: it was made by this program on this computer,
    /// and what it was is not known any more.
    pub fn issue(&self, mailbox: &str, name: &str) -> Result<String> {
        self.revoke(mailbox, name)?;
        let password = new_password()?;
        self.write(
            "add/app-passwd",
            &json!({
                "username": mailbox,
                "app_name": name,
                "app_passwd": password,
                "app_passwd2": password,
                "active": 1,
                "protocols": ["imap_access"],
            }),
        )?;
        Ok(password)
    }

    /// Takes away the app passwords of `mailbox` that are called `name`,
    /// and says how many there were.
    pub fn revoke(&self, mailbox: &str, name: &str) -> Result<usize> {
        let ours: Vec<String> = self
            .app_passwords(mailbox)?
            .into_iter()
            .filter(|password| password.name == name)
            .map(|password| password.id)
            .collect();
        if !ours.is_empty() {
            self.write("delete/app-passwd", &json!(ours))?;
        }
        Ok(ours.len())
    }

    /// The server's own record of the key in use: its id, what it may do
    /// and whether it is the service key of the server's configuration.
    /// The key finds itself by its value; a key that may only read cannot
    /// see the list at all.
    fn own_key(&self) -> Result<(String, Access, bool)> {
        let listed = match self.read("get/api-key/all")? {
            Value::Array(listed) => listed,
            _ => Vec::new(),
        };
        let mut ours = listed
            .iter()
            .filter(|key| text(key.get("api_key")) == self.key);
        match (ours.next(), ours.next()) {
            (Some(key), None) => Ok((
                text(key.get("id")),
                if text(key.get("access")) == "rw" {
                    Access::ReadWrite
                } else {
                    Access::ReadOnly
                },
                yes(key.get("service")),
            )),
            _ => Err(MailcowError::KeyNotFound),
        }
    }

    /// What the key may do. A key that may only read cannot see the
    /// server's keys, which is how it is told.
    pub fn access(&self) -> Result<Access> {
        Ok(self.rights()?.access)
    }

    /// What the key may do, and whether it is one the server lets nobody
    /// change.
    pub fn rights(&self) -> Result<Rights> {
        match self.own_key() {
            Ok((_, access, service)) => Ok(Rights { access, service }),
            Err(MailcowError::KeyNotFound) => Ok(Rights {
                access: Access::ReadOnly,
                service: false,
            }),
            Err(error) => Err(error),
        }
    }

    /// Makes the key in use read-only, and makes sure that it is: once it
    /// returns well, the key can list mailboxes and nothing more. The key
    /// cannot undo this itself; only the server's administrator can, in
    /// mailcow's own pages. Other programs that use the same key stop
    /// being able to write too.
    pub fn make_read_only(&self) -> Result<()> {
        let (id, access, service) = self.own_key()?;
        if service {
            return Err(MailcowError::ServiceKey);
        }
        if access == Access::ReadWrite {
            self.write(
                "edit/api-key",
                &json!({ "items": [id], "attr": { "access": "ro" } }),
            )?;
        }
        // Taking away a password that does not exist changes nothing if it
        // is let through, and must not be let through.
        match self.call("delete/app-passwd", Some(&json!(["0"]))) {
            Err(MailcowError::ReadOnly) => Ok(()),
            Ok(_) => Err(MailcowError::StillWrites),
            Err(error) => Err(error),
        }
    }
}

/// Why a mailbox could not be opened.
#[derive(Debug, Error)]
pub enum OpenError {
    #[error(transparent)]
    Mailcow(#[from] MailcowError),
    /// The server made the app password, and the login with it failed. The
    /// password was taken away again.
    #[error("the login with the new app password failed")]
    Login(#[source] ImapError),
}

/// How often a login with a password just made is tried, and how long is
/// waited in between: the mail server may need a moment to learn of it.
const LOGIN_TRIES: usize = 4;
const LOGIN_WAIT: Duration = Duration::from_secs(2);

/// Gives `mailbox` an app password and proves it: logs in over IMAP with
/// it and lists the folders that can hold mail. Returns the password and
/// the folders. If the login does not work the password is taken away
/// again, so that nothing is left on the server that nobody uses.
///
/// The calls to the API block; run this where that is allowed.
pub async fn open_mailbox(
    server: &Server,
    mailbox: &str,
    imap: &imap::Server,
) -> std::result::Result<(String, Vec<ServerFolder>), OpenError> {
    let name = app_name();
    let password = server.issue(mailbox, &name)?;
    let mut tries = 0;
    let listed = loop {
        tries += 1;
        let listed = async {
            let mut connection = Connection::connect(imap, mailbox, password.as_str()).await?;
            let listed = connection.list_folders().await;
            let _ = connection.logout().await;
            listed
        }
        .await;
        match listed {
            Err(ImapError::LoginRefused(_)) if tries < LOGIN_TRIES => {
                tokio::time::sleep(LOGIN_WAIT).await
            }
            listed => break listed,
        }
    };
    match listed {
        Ok(folders) => Ok((
            password,
            folders
                .into_iter()
                .filter(|folder| folder.selectable)
                .collect(),
        )),
        Err(error) => {
            let _ = server.revoke(mailbox, &name);
            Err(OpenError::Login(error))
        }
    }
}

/// Where the mailboxes of a mailcow server are read over IMAP unless the
/// administrator says otherwise: the server itself, port 993, encrypted.
/// A test's stand-in: with `IMAPBRO_TEST_MAILCOW_IMAP=127.0.0.1:<port>` it
/// is there, unencrypted.
pub fn imap_of(server: &Server) -> (String, u16, Security) {
    #[cfg(feature = "test-hooks")]
    if let Some((host, port)) = std::env::var("IMAPBRO_TEST_MAILCOW_IMAP")
        .ok()
        .as_deref()
        .and_then(|address| address.rsplit_once(':'))
        .and_then(|(host, port)| Some((host.to_owned(), port.parse().ok()?)))
    {
        return (host, port, Security::Plain);
    }
    (server.host().to_owned(), 993, Security::Tls)
}

/// The name this program's app passwords have on the server: the program's
/// name and this computer's, so that the administrator and the mailbox's
/// owner can tell what it is and which installation made it.
pub fn app_name() -> String {
    let computer = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let computer: String = computer
        .trim()
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        .take(40)
        .collect();
    if computer.is_empty() {
        "ImapBro".to_owned()
    } else {
        format!("ImapBro - {computer}")
    }
}

/// A password nobody will type: forty random letters and digits, with one
/// of each kind and a sign among them for a server that asks for that.
fn new_password() -> Result<String> {
    const LETTERS: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut password = String::with_capacity(PASSWORD_LENGTH);
    let mut bytes = [0u8; 1];
    while password.len() < PASSWORD_LENGTH - 4 {
        getrandom::fill(&mut bytes).map_err(|_| MailcowError::NoRandom)?;
        // Bytes past the last whole run of the alphabet would favour its
        // first letters; they are thrown again.
        let limit = (256 / LETTERS.len()) * LETTERS.len();
        if (bytes[0] as usize) < limit {
            password.push(LETTERS[bytes[0] as usize % LETTERS.len()] as char);
        }
    }
    password.push_str("-aZ7");
    Ok(password)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_taken_with_or_without_its_scheme_and_never_unencrypted() {
        let server = Server::new(" Mail.Example.com/ ", "key").unwrap();
        assert_eq!(server.base, "https://Mail.Example.com");
        assert_eq!(server.host(), "mail.example.com");
        let server = Server::new("https://mail.example.com:8443", "key").unwrap();
        assert_eq!(server.host(), "mail.example.com");
        assert!(matches!(
            Server::new("http://mail.example.com", "key"),
            Err(MailcowError::NotSecure)
        ));
        assert!(matches!(
            Server::new("", "key"),
            Err(MailcowError::NoAddress)
        ));
        assert!(matches!(
            Server::new("mail.example.com", " "),
            Err(MailcowError::NoKey)
        ));
    }

    #[test]
    fn a_password_is_long_mixed_and_never_the_same() {
        let first = new_password().unwrap();
        let second = new_password().unwrap();
        assert_eq!(first.len(), PASSWORD_LENGTH);
        assert_ne!(first, second);
        assert!(first.chars().any(|c| c.is_ascii_lowercase()));
        assert!(first.chars().any(|c| c.is_ascii_uppercase()));
        assert!(first.chars().any(|c| c.is_ascii_digit()));
        assert!(first.chars().any(|c| !c.is_ascii_alphanumeric()));
        assert!(first.is_ascii());
    }

    #[test]
    fn a_write_is_judged_by_what_it_says_not_by_its_status() {
        let answer = |body: &str| Answer {
            status: 200,
            body: body.to_owned(),
        };
        assert!(
            answer(r#"[{"type":"success","msg":["app_passwd_added"]}]"#)
                .written()
                .is_ok()
        );
        assert!(answer(r#"{"type":"success","msg":"ok"}"#).written().is_ok());
        let refused =
            answer(r#"[{"type":"success"},{"type":"danger","msg":["password_complexity","8"]}]"#)
                .written()
                .unwrap_err();
        assert_eq!(
            refused.to_string(),
            "the server refused: password_complexity 8"
        );
        assert!(answer("[]").written().is_err());
        assert!(answer("<html>").written().is_err());
    }

    #[test]
    fn what_the_server_sends_as_text_or_as_a_number_is_read_either_way() {
        assert_eq!(number(Some(&json!("33982"))), 33982);
        assert_eq!(number(Some(&json!(33982))), 33982);
        assert_eq!(number(None), 0);
        assert!(yes(Some(&json!("1"))) && yes(Some(&json!(1))) && yes(Some(&json!(true))));
        assert!(!yes(Some(&json!("0"))) && !yes(Some(&json!(0))) && !yes(None));
    }

    #[test]
    fn the_name_on_the_server_says_whose_it_is() {
        assert!(app_name().starts_with("ImapBro"));
    }
}
