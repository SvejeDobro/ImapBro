//! Talking to IMAP servers.

pub mod mutf7;

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_imap::imap_proto::Response;
use async_imap::imap_proto::rfc3501::{Outcome, ResponseCode, Status};
use async_imap::imap_proto::rfc4315::UidSetMember;
use async_imap::types::{Fetch, Flag, Name, NameAttribute};
use async_imap::{Client, Session};
use futures_util::TryStreamExt;
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Instant, Sleep};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::{self, CryptoProvider};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{self, ClientConfig, DigitallySignedStruct, SignatureScheme};

use crate::ContentHash;
use crate::archive::{Account, Security};

/// Time allowed for connecting, the TLS handshake and logging in together.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a connection may stay silent while an answer is awaited, or
/// refuse to take what is sent, before it is given up. A server that has
/// gone away without closing the connection would otherwise hold a sync or
/// a restore for ever. It is long because a server may need minutes to list
/// a very large folder before its first byte.
const SILENCE_TIMEOUT: Duration = Duration::from_secs(300);
/// Environment variable that sets another length, in seconds, for tests.
const SILENCE_VARIABLE: &str = "IMAPBRO_SILENCE_SECONDS";

pub type Result<T> = std::result::Result<T, ImapError>;

#[derive(Debug, thiserror::Error)]
pub enum ImapError {
    #[error("cannot connect to {host}:{port}")]
    Connect {
        host: String,
        port: u16,
        #[source]
        source: io::Error,
    },
    #[error("{host}:{port} did not answer in time")]
    Timeout { host: String, port: u16 },
    #[error("{0:?} is not a valid server name")]
    InvalidHostName(String),
    #[error("the account holds imported mail and has no server to connect to")]
    NoServer,
    #[error("cannot establish a secure connection")]
    Tls(#[source] io::Error),
    #[error("cannot set up TLS")]
    TlsSetup(#[source] rustls::Error),
    #[error("the server closed the connection without a greeting")]
    NoGreeting,
    #[error("the server does not accept STARTTLS")]
    StartTlsRefused(#[source] async_imap::error::Error),
    #[error("the server refused the login: {0}")]
    LoginRefused(String),
    #[error("the server reports no UIDVALIDITY for {0}, so its messages cannot be tracked")]
    NoUidValidity(String),
    #[error("the connection is not encrypted, so the server shows no certificate")]
    NoCertificate,
    #[error("{0:?} cannot be used as a folder name")]
    InvalidFolderName(String),
    #[error("the server refused the message: {0}")]
    Rejected(String),
    /// The server answered a command with `NO`; these are its words.
    #[error("the server said no: {0}")]
    Refused(String),
    #[error("IMAP command failed")]
    Command(#[source] async_imap::error::Error),
}

impl From<async_imap::error::Error> for ImapError {
    fn from(error: async_imap::error::Error) -> Self {
        match error {
            async_imap::error::Error::No(reason) => Self::Refused(server_text(&reason).to_owned()),
            other => Self::Command(other),
        }
    }
}

/// Whether the server's TLS certificate has to be valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CertificateCheck {
    /// The certificate must be trusted by the operating system and match the
    /// host name.
    #[default]
    Verify,
    /// As `Verify`, and additionally the one certificate with this SHA-256 is
    /// accepted whatever is wrong with it. This is how a server with a
    /// self-signed or mismatched certificate is trusted: the user confirms its
    /// fingerprint once and it is remembered with the account.
    Pinned(ContentHash),
    /// Any certificate is accepted. The connection is encrypted but the server
    /// is not authenticated. For reading a certificate's fingerprint and for
    /// tests.
    AcceptAny,
}

/// Where and how to connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub certificates: CertificateCheck,
}

impl Server {
    /// The connection settings of an archived account, trusting the
    /// certificate pinned for it, if any. A local account has no server; what
    /// this returns for one has an empty host, which nothing connects to
    /// ([`ImapError::NoServer`]).
    pub fn for_account(account: &Account) -> Self {
        Self {
            host: account.host.clone(),
            port: account.port,
            security: account.security,
            certificates: match account.certificate_pin {
                Some(pin) => CertificateCheck::Pinned(pin),
                None => CertificateCheck::Verify,
            },
        }
    }
}

/// Connects far enough to see the server's TLS certificate and returns its
/// SHA-256 fingerprint, without judging the certificate and without logging in.
pub async fn probe_certificate(server: &Server) -> Result<ContentHash> {
    let probe = Server {
        certificates: CertificateCheck::AcceptAny,
        ..server.clone()
    };
    let seen = SeenCertificate::default();
    match tokio::time::timeout(CONNECT_TIMEOUT, establish(&probe, &seen, &Ended::default())).await {
        Ok(result) => result.map(|_| ())?,
        Err(_) => {
            return Err(ImapError::Timeout {
                host: server.host.clone(),
                port: server.port,
            });
        }
    }
    let fingerprint = *seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    fingerprint.ok_or(ImapError::NoCertificate)
}

/// Where the certificate verifier leaves the fingerprint of what it was shown.
type SeenCertificate = Arc<Mutex<Option<ContentHash>>>;

/// A mailbox as the server lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerFolder {
    /// The name exactly as the server sends it (modified UTF-7). This is what
    /// identifies the folder in commands and in the archive.
    pub name: String,
    /// The name decoded for people to read.
    pub display_name: String,
    /// Hierarchy separator, if the server has hierarchy.
    pub delimiter: Option<String>,
    /// SPECIAL-USE role such as `\Sent`, if the server declares one.
    pub special_use: Option<&'static str>,
    /// False for names that only exist as parents of other folders.
    pub selectable: bool,
}

/// What the server says about a folder when it is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mailbox {
    pub uid_validity: u32,
    /// Number of messages in the folder.
    pub exists: u32,
}

/// A message in the open folder, without its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMessage {
    pub uid: u32,
    /// Sorted, without the session-only `\Recent`.
    pub flags: Vec<String>,
    pub size: u32,
}

/// A message fetched from the open folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedMessage {
    pub uid: u32,
    /// Sorted, without the session-only `\Recent`.
    pub flags: Vec<String>,
    /// When the server received the message, as Unix seconds.
    pub internal_date: Option<i64>,
    /// The message exactly as the server holds it.
    pub raw: Vec<u8>,
}

/// Decodes a folder name as stored in the archive for display.
pub fn display_name(name: &str) -> String {
    mutf7::decode(name).unwrap_or_else(|| name.to_owned())
}

pub(crate) trait Stream: AsyncRead + AsyncWrite + Unpin + Send + Debug {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Debug> Stream for T {}
pub(crate) type BoxedStream = Box<dyn Stream>;

/// Whether the server has closed the connection.
#[derive(Debug, Clone, Default)]
struct Ended(Arc<AtomicBool>);

/// A connection that notes when the other side closes it.
#[derive(Debug)]
struct Heard<S> {
    inner: S,
    ended: Ended,
}

impl<S: AsyncRead + Unpin> AsyncRead for Heard<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buffer.filled().len();
        let read = Pin::new(&mut this.inner).poll_read(context, buffer);
        // Reading nothing into a buffer that has room is how the end shows.
        if matches!(read, Poll::Ready(Ok(())))
            && buffer.filled().len() == before
            && buffer.remaining() > 0
        {
            this.ended.0.store(true, Ordering::Relaxed);
        }
        read
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Heard<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(context, bytes)
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(context)
    }
}

/// A connection that fails once it has been silent for too long: a read
/// that gets nothing, or a write that nothing takes, for `limit`.
#[derive(Debug)]
struct Watched<S> {
    inner: S,
    limit: Duration,
    reading: Pin<Box<Sleep>>,
    /// Whether a read is being waited for; the clock runs only then.
    read_waits: bool,
    writing: Pin<Box<Sleep>>,
    write_waits: bool,
}

impl<S> Watched<S> {
    fn new(inner: S) -> Self {
        let limit = std::env::var(SILENCE_VARIABLE)
            .ok()
            .and_then(|seconds| seconds.parse().ok())
            .map_or(SILENCE_TIMEOUT, Duration::from_secs);
        Self::with_limit(inner, limit)
    }

    fn with_limit(inner: S, limit: Duration) -> Self {
        Self {
            inner,
            limit,
            reading: Box::pin(tokio::time::sleep(limit)),
            read_waits: false,
            writing: Box::pin(tokio::time::sleep(limit)),
            write_waits: false,
        }
    }
}

/// Runs the clock of one direction: `ready` says the stream moved, so the
/// clock stops; otherwise it starts if it was not running, and an error
/// comes back once it has run out.
fn watch(
    clock: &mut Pin<Box<Sleep>>,
    waits: &mut bool,
    limit: Duration,
    ready: bool,
    context: &mut Context<'_>,
) -> io::Result<()> {
    if ready {
        *waits = false;
        return Ok(());
    }
    if !*waits {
        clock.as_mut().reset(Instant::now() + limit);
        *waits = true;
    }
    if clock.as_mut().poll(context).is_ready() {
        *waits = false;
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("the server has been silent for {} seconds", limit.as_secs()),
        ));
    }
    Ok(())
}

impl<S: AsyncRead + Unpin> AsyncRead for Watched<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let read = Pin::new(&mut this.inner).poll_read(context, buffer);
        watch(
            &mut this.reading,
            &mut this.read_waits,
            this.limit,
            read.is_ready(),
            context,
        )?;
        read
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Watched<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let written = Pin::new(&mut this.inner).poll_write(context, bytes);
        watch(
            &mut this.writing,
            &mut this.write_waits,
            this.limit,
            written.is_ready(),
            context,
        )?;
        written
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let flushed = Pin::new(&mut this.inner).poll_flush(context);
        watch(
            &mut this.writing,
            &mut this.write_waits,
            this.limit,
            flushed.is_ready(),
            context,
        )?;
        flushed
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(context)
    }
}

/// What a mailbox is logged in to with.
#[derive(Clone, PartialEq, Eq)]
pub enum Login {
    Password(String),
    /// An OAuth 2.0 access token (`crate::oauth`), presented with XOAUTH2.
    Token(String),
}

// A secret must not reach a log through `{:?}`.
impl Debug for Login {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Password(_) => "Login::Password",
            Self::Token(_) => "Login::Token",
        })
    }
}

impl From<&str> for Login {
    fn from(password: &str) -> Self {
        Self::Password(password.to_owned())
    }
}

impl From<&String> for Login {
    fn from(password: &String) -> Self {
        Self::Password(password.clone())
    }
}

impl From<&Login> for Login {
    fn from(login: &Login) -> Self {
        login.clone()
    }
}

/// The XOAUTH2 conversation: the user and the token in one message. A
/// server that refuses answers with one more challenge, which says why, and
/// waits for an empty line before it says no.
struct XOAuth2 {
    message: Option<String>,
}

impl XOAuth2 {
    fn new(username: &str, token: &str) -> Self {
        Self {
            message: Some(format!("user={username}\x01auth=Bearer {token}\x01\x01")),
        }
    }
}

impl async_imap::Authenticator for XOAuth2 {
    type Response = String;

    fn process(&mut self, _challenge: &[u8]) -> String {
        self.message.take().unwrap_or_default()
    }
}

/// A logged-in IMAP session.
pub struct Connection {
    pub(crate) session: Session<BoxedStream>,
    ended: Ended,
}

impl Connection {
    /// Connects to the server and logs in, with a password (a `&str` is
    /// one) or a [`Login`].
    pub async fn connect(server: &Server, username: &str, login: impl Into<Login>) -> Result<Self> {
        let login = login.into();
        let attempt = Self::connect_inner(server, username, &login);
        match tokio::time::timeout(CONNECT_TIMEOUT, attempt).await {
            Ok(result) => result,
            Err(_) => Err(ImapError::Timeout {
                host: server.host.clone(),
                port: server.port,
            }),
        }
    }

    async fn connect_inner(server: &Server, username: &str, login: &Login) -> Result<Self> {
        // A user name and a token travel inside one message as they are; a
        // line break or the separator in either would let it pose as more.
        const FORGING: [char; 3] = ['\x01', '\r', '\n'];
        if let Login::Token(token) = login
            && (username.contains(FORGING) || token.contains(FORGING))
        {
            return Err(ImapError::LoginRefused(
                "the user name or the token cannot be sent".to_owned(),
            ));
        }
        let ended = Ended::default();
        let client = establish(server, &SeenCertificate::default(), &ended).await?;
        let logged_in = match login {
            Login::Password(password) => client.login(username, password).await,
            Login::Token(token) => {
                client
                    .authenticate("XOAUTH2", XOAuth2::new(username, token))
                    .await
            }
        };
        let session = logged_in.map_err(|(error, _)| match error {
            async_imap::error::Error::No(reason) => {
                ImapError::LoginRefused(server_text(&reason).to_owned())
            }
            other => other.into(),
        })?;
        Ok(Self { session, ended })
    }

    /// Says whether an answer that came as a list came whole. A list that
    /// the server stopped sending, because the connection closed, ends like
    /// one that is complete; taking it for complete would make folders and
    /// messages look as if they had left the server.
    fn whole(&self) -> Result<()> {
        if self.ended.0.load(Ordering::Relaxed) {
            return Err(ImapError::Command(async_imap::error::Error::ConnectionLost));
        }
        Ok(())
    }

    /// Lists every folder of the account.
    pub async fn list_folders(&mut self) -> Result<Vec<ServerFolder>> {
        let names: Vec<Name> = self
            .session
            .list(Some(""), Some("*"))
            .await?
            .try_collect()
            .await?;
        self.whole()?;
        let mut folders: Vec<ServerFolder> = names.iter().map(server_folder).collect();
        folders.sort_by(|a, b| a.name.cmp(&b.name));
        folders.dedup_by(|a, b| a.name == b.name);
        Ok(folders)
    }

    /// Number of messages in a folder, without selecting it.
    pub async fn message_count(&mut self, folder: &str) -> Result<u32> {
        Ok(self.session.status(folder, "(MESSAGES)").await?.exists)
    }

    /// Creates a folder. `name` is the name as sent to the server; use
    /// [`mutf7::encode`] for names outside ASCII.
    pub async fn create_folder(&mut self, name: &str) -> Result<()> {
        Ok(self.session.create(name).await?)
    }

    /// Opens a folder read-only. Nothing on the server changes, not even the
    /// `\Recent` flags.
    pub async fn examine(&mut self, folder: &str) -> Result<Mailbox> {
        let mailbox = self.session.examine(folder).await?;
        Ok(Mailbox {
            uid_validity: mailbox
                .uid_validity
                .ok_or_else(|| ImapError::NoUidValidity(display_name(folder)))?,
            exists: mailbox.exists,
        })
    }

    /// Lists every message of the open folder: UID, flags and size.
    pub async fn list_messages(&mut self) -> Result<Vec<RemoteMessage>> {
        // A server may tell of one message in more than one answer, the
        // flags in one and the size in another; they are put together.
        // Each answer is read and let go as it comes: an answer keeps the
        // block of the connection's buffer it was read from, four
        // kilobytes at the least, so keeping them all until the last would
        // take a third of a gigabyte for a folder of fifty thousand.
        let mut messages: BTreeMap<u32, RemoteMessage> = BTreeMap::new();
        let mut fetches = self
            .session
            .uid_fetch("1:*", "(UID FLAGS RFC822.SIZE)")
            .await?;
        while let Some(fetch) = fetches.try_next().await? {
            let fetch = &fetch;
            let Some(uid) = fetch.uid else { continue };
            let message = messages.entry(uid).or_insert(RemoteMessage {
                uid,
                flags: Vec::new(),
                size: 0,
            });
            merge_flags(&mut message.flags, flags_of(fetch));
            if let Some(size) = fetch.size {
                message.size = size;
            }
        }
        drop(fetches);
        self.whole()?;
        Ok(messages.into_values().collect())
    }

    /// Fetches whole messages from the open folder without marking them as
    /// read. UIDs that no longer exist are simply absent from the result.
    pub async fn fetch_messages(&mut self, uids: &[u32]) -> Result<Vec<FetchedMessage>> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        // As in `list_messages`: what is said of one message in several
        // answers is put together, and each answer is let go once read, so
        // that a batch is held once and not twice.
        // The message itself may come last, or not at all.
        let mut messages: BTreeMap<u32, (FetchedMessage, bool)> = BTreeMap::new();
        let mut fetches = self
            .session
            .uid_fetch(uid_set(uids), "(UID FLAGS INTERNALDATE BODY.PEEK[])")
            .await?;
        while let Some(fetch) = fetches.try_next().await? {
            let fetch = &fetch;
            let Some(uid) = fetch.uid else { continue };
            let (message, has_body) = messages.entry(uid).or_insert((
                FetchedMessage {
                    uid,
                    flags: Vec::new(),
                    internal_date: None,
                    raw: Vec::new(),
                },
                false,
            ));
            merge_flags(&mut message.flags, flags_of(fetch));
            if let Some(date) = fetch.internal_date() {
                message.internal_date = Some(date.timestamp());
            }
            if let Some(body) = fetch.body() {
                message.raw = body.to_vec();
                *has_body = true;
            }
        }
        drop(fetches);
        self.whole()?;
        Ok(messages
            .into_values()
            .filter_map(|(message, has_body)| has_body.then_some(message))
            .collect())
    }

    /// Adds a message to a folder with the given flags and received date.
    /// Returns the UID the server gave it, if the server tells (UIDPLUS).
    ///
    /// A message the server refuses is [`ImapError::Rejected`]; the connection
    /// stays usable.
    pub async fn append(
        &mut self,
        folder: &str,
        flags: &[String],
        internal_date: Option<i64>,
        raw: &[u8],
    ) -> Result<Option<u32>> {
        // async-imap's own `append` drops the APPENDUID response code, so the
        // command is spoken by hand here.
        let mut command = format!("APPEND {} ({})", quote(folder)?, flags.join(" "));
        if let Some(date) = internal_date {
            command.push_str(&format!(" \"{}\"", imap_date_time(date)));
        }
        command.push_str(&format!(" {{{}}}", raw.len()));
        let id = self.session.run_command(&command).await?;

        // The server either asks for the message or refuses the command.
        loop {
            let response = received(self.session.read_response().await)?;
            match response.parsed() {
                Response::Continue(_) => break,
                Response::Done { tag, outcome, .. } if *tag == id => {
                    return Err(ImapError::Rejected(outcome_text(outcome)));
                }
                _ => {}
            }
        }

        let stream = self.session.as_mut();
        let sent = async {
            stream.write_all(raw).await?;
            stream.write_all(b"\r\n").await?;
            stream.flush().await
        };
        sent.await
            .map_err(|source| ImapError::Command(source.into()))?;

        loop {
            let response = received(self.session.read_response().await)?;
            if let Response::Done {
                tag,
                status,
                outcome,
            } = response.parsed()
                && *tag == id
            {
                return match status {
                    Status::Ok => Ok(match &outcome.code {
                        Some(ResponseCode::AppendUid(_, uids)) => {
                            uids.first().map(|member| match member {
                                UidSetMember::Uid(uid) => *uid,
                                UidSetMember::UidRange(range) => *range.start(),
                            })
                        }
                        _ => None,
                    }),
                    _ => Err(ImapError::Rejected(outcome_text(outcome))),
                };
            }
        }
    }

    /// The Message-ID of each of the given messages of the open folder, or
    /// `None` for a message that has none. A message that is no longer
    /// there is left out.
    pub async fn message_ids(&mut self, uids: &[u32]) -> Result<Vec<(u32, Option<String>)>> {
        let mut ids = Vec::new();
        for chunk in uids.chunks(500) {
            let fetches: Vec<Fetch> = self
                .session
                .uid_fetch(
                    uid_set(chunk),
                    "(UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])",
                )
                .await?
                .try_collect()
                .await?;
            self.whole()?;
            ids.extend(
                fetches
                    .iter()
                    .filter_map(|fetch| Some((fetch.uid?, fetch.header().and_then(message_id)))),
            );
        }
        Ok(ids)
    }

    /// Says goodbye to the server.
    pub async fn logout(mut self) -> Result<()> {
        Ok(self.session.logout().await?)
    }
}

/// Adds flags to a sorted list of flags, each once.
fn merge_flags(flags: &mut Vec<String>, more: Vec<String>) {
    flags.extend(more);
    flags.sort();
    flags.dedup();
}

/// Unwraps what the session read: an error or the end of the stream both mean
/// the conversation with the server is over.
fn received<T>(read: io::Result<Option<T>>) -> Result<T> {
    match read {
        Ok(Some(response)) => Ok(response),
        Ok(None) => Err(ImapError::Command(async_imap::error::Error::ConnectionLost)),
        Err(source) => Err(ImapError::Command(source.into())),
    }
}

/// Writes a mailbox name as an IMAP quoted string.
fn quote(name: &str) -> Result<String> {
    if name.contains(['\r', '\n']) || !name.is_ascii() {
        return Err(ImapError::InvalidFolderName(name.to_owned()));
    }
    let mut quoted = String::with_capacity(name.len() + 2);
    quoted.push('"');
    for character in name.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    Ok(quoted)
}

fn outcome_text(outcome: &Outcome<'_>) -> String {
    outcome
        .information
        .as_deref()
        .unwrap_or("no reason given")
        .to_owned()
}

/// Finds the Message-ID in a message or in its header block. The value is
/// returned as written, angle brackets included, for comparing messages.
pub fn message_id(message: &[u8]) -> Option<String> {
    const NAME: &[u8] = b"message-id:";
    let mut lines = message.split(|&byte| byte == b'\n').peekable();
    while let Some(line) = lines.next() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            // End of the header block.
            return None;
        }
        if line.len() < NAME.len() || !line[..NAME.len()].eq_ignore_ascii_case(NAME) {
            continue;
        }
        let mut value = line[NAME.len()..].to_vec();
        // The value may continue on following lines that start with space.
        while let Some(next) = lines.peek() {
            if !next.starts_with(b" ") && !next.starts_with(b"\t") {
                break;
            }
            value.extend_from_slice(next.strip_suffix(b"\r").unwrap_or(next));
            lines.next();
        }
        let value = String::from_utf8_lossy(&value).trim().to_owned();
        return (!value.is_empty()).then_some(value);
    }
    None
}

fn flags_of(fetch: &Fetch) -> Vec<String> {
    let mut flags: Vec<String> = fetch
        .flags()
        .filter_map(|flag| match flag {
            Flag::Seen => Some("\\Seen".to_owned()),
            Flag::Answered => Some("\\Answered".to_owned()),
            Flag::Flagged => Some("\\Flagged".to_owned()),
            Flag::Deleted => Some("\\Deleted".to_owned()),
            Flag::Draft => Some("\\Draft".to_owned()),
            Flag::Custom(keyword) => Some(keyword.into_owned()),
            // `\Recent` belongs to a session, not to the message.
            Flag::Recent | Flag::MayCreate => None,
        })
        .collect();
    flags.sort();
    flags.dedup();
    flags
}

/// Writes sorted UIDs as an IMAP sequence set, e.g. `1:3,7,9:10`.
fn uid_set(uids: &[u32]) -> String {
    let mut set = String::new();
    let mut index = 0;
    while index < uids.len() {
        let first = uids[index];
        let mut last = first;
        while index + 1 < uids.len() && uids[index + 1] == last + 1 {
            index += 1;
            last = uids[index];
        }
        if !set.is_empty() {
            set.push(',');
        }
        set.push_str(&first.to_string());
        if last != first {
            set.push(':');
            set.push_str(&last.to_string());
        }
        index += 1;
    }
    set
}

/// Formats Unix seconds as an IMAP date-time in UTC,
/// e.g. `05-Nov-2026 09:30:00 +0000`.
fn imap_date_time(unix_seconds: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = unix_seconds.div_euclid(86_400);
    let seconds = unix_seconds.rem_euclid(86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{day:02}-{}-{year:04} {:02}:{:02}:{:02} +0000",
        MONTHS[(month - 1) as usize],
        seconds / 3_600,
        seconds % 3_600 / 60,
        seconds % 60
    )
}

/// Picks the server's own words out of async-imap's rendering of a `NO`
/// response, which looks like `code: None, info: Some("...")` or like
/// `outcome: Outcome { code: None, information: Some("...") }`.
fn server_text(reason: &str) -> &str {
    ["info: Some(\"", "information: Some(\""]
        .iter()
        .find_map(|start| reason.split_once(start))
        .and_then(|(_, rest)| {
            rest.strip_suffix("\") }")
                .or_else(|| rest.strip_suffix("\")"))
        })
        .unwrap_or(reason)
}

async fn read_greeting<T>(client: &mut Client<T>) -> Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + Debug + Send,
{
    match client.read_response().await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(ImapError::NoGreeting),
        Err(source) => Err(ImapError::Command(source.into())),
    }
}

/// Connects and gets as far as an IMAP client that is ready to log in.
/// A test's stand-in for Gmail: with `IMAPBRO_TEST_GMAIL=127.0.0.1:<port>`
/// what is meant for Google's IMAP server goes there instead, unencrypted.
/// Everything above the connection is then as it is with Google: the
/// account's host, its entry in the credential store, the sign-in.
#[cfg(feature = "test-hooks")]
fn stand_in(server: &Server) -> Option<Server> {
    crate::oauth::Provider::for_host(&server.host)?;
    let address = std::env::var("IMAPBRO_TEST_GMAIL").ok()?;
    let (host, port) = address.rsplit_once(':')?;
    Some(Server {
        host: host.to_owned(),
        port: port.parse().ok()?,
        security: Security::Plain,
        certificates: server.certificates,
    })
}

async fn establish(
    server: &Server,
    seen: &SeenCertificate,
    ended: &Ended,
) -> Result<Client<BoxedStream>> {
    let heard = |inner| Heard {
        inner,
        ended: ended.clone(),
    };
    // A local account (`Account::is_local`). Asking the resolver about an
    // empty name would only produce an error nobody can make sense of.
    if server.host.is_empty() {
        return Err(ImapError::NoServer);
    }
    #[cfg(feature = "test-hooks")]
    let stand_in = stand_in(server);
    #[cfg(feature = "test-hooks")]
    let server = stand_in.as_ref().unwrap_or(server);
    let tcp = TcpStream::connect((server.host.as_str(), server.port))
        .await
        .map_err(|source| ImapError::Connect {
            host: server.host.clone(),
            port: server.port,
            source,
        })?;
    let tcp = Watched::new(tcp);

    match server.security {
        Security::Tls => {
            let tls = secure(tcp, server, seen).await?;
            let mut client = Client::new(Box::new(Heard {
                inner: tls,
                ended: ended.clone(),
            }) as BoxedStream);
            read_greeting(&mut client).await?;
            Ok(client)
        }
        Security::StartTls => {
            let mut plain = Client::new(tcp);
            read_greeting(&mut plain).await?;
            plain
                .run_command_and_check_ok("STARTTLS", None)
                .await
                .map_err(ImapError::StartTlsRefused)?;
            // `into_inner` drops anything the server sent before the
            // handshake, so nothing unencrypted is trusted afterwards.
            let tls = secure(plain.into_inner(), server, seen).await?;
            Ok(Client::new(Box::new(Heard {
                inner: tls,
                ended: ended.clone(),
            }) as BoxedStream))
        }
        Security::Plain => {
            let mut client = Client::new(Box::new(heard(tcp)) as BoxedStream);
            read_greeting(&mut client).await?;
            Ok(client)
        }
    }
}

async fn secure(
    tcp: Watched<TcpStream>,
    server: &Server,
    seen: &SeenCertificate,
) -> Result<tokio_rustls::client::TlsStream<Watched<TcpStream>>> {
    let provider = Arc::new(crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(ImapError::TlsSetup)?;
    let lenient = |pin, trusted| {
        builder
            .clone()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(LenientVerifier {
                provider: provider.clone(),
                pin,
                trusted,
                seen: seen.clone(),
            }))
            .with_no_client_auth()
    };
    let config = match server.certificates {
        CertificateCheck::Verify => builder
            .clone()
            .with_platform_verifier()
            .map_err(ImapError::TlsSetup)?
            .with_no_client_auth(),
        CertificateCheck::Pinned(pin) => {
            let trusted = rustls_platform_verifier::Verifier::new(provider.clone())
                .map_err(ImapError::TlsSetup)?;
            lenient(Some(pin), Some(trusted))
        }
        CertificateCheck::AcceptAny => lenient(None, None),
    };
    let name = ServerName::try_from(server.host.clone())
        .map_err(|_| ImapError::InvalidHostName(server.host.clone()))?;
    TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .map_err(ImapError::Tls)
}

/// Accepts a certificate the operating system would not: the pinned one, or
/// with no pin any at all. It still checks that the server holds the matching
/// private key, and notes the fingerprint of what it was shown.
#[derive(Debug)]
struct LenientVerifier {
    provider: Arc<CryptoProvider>,
    /// The certificate to accept regardless; `None` accepts every certificate.
    pin: Option<ContentHash>,
    /// Judges certificates other than the pinned one.
    trusted: Option<rustls_platform_verifier::Verifier>,
    seen: SeenCertificate,
}

impl ServerCertVerifier for LenientVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let fingerprint = ContentHash::of(end_entity.as_ref());
        *self
            .seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(fingerprint);
        match (self.pin, &self.trusted) {
            (None, _) => Ok(ServerCertVerified::assertion()),
            (Some(pin), _) if pin == fingerprint => Ok(ServerCertVerified::assertion()),
            (Some(_), Some(trusted)) => trusted.verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                now,
            ),
            (Some(_), None) => Err(rustls::Error::General(
                "the server's certificate is not the pinned one".to_owned(),
            )),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// A folder name as the server means it. The parser hands on a quoted name
/// as it was written, with a backslash before every quote and backslash in
/// it; those are taken off here. (A name sent as a literal comes the same
/// way and has none to take off, unless it really holds a backslash before
/// a quote or another backslash, which this cannot tell apart.)
fn unescaped(name: &str) -> String {
    let mut plain = String::with_capacity(name.len());
    let mut characters = name.chars().peekable();
    while let Some(character) = characters.next() {
        match (character, characters.peek()) {
            ('\\', Some(&next)) if next == '"' || next == '\\' => {
                plain.push(next);
                characters.next();
            }
            _ => plain.push(character),
        }
    }
    plain
}

fn server_folder(name: &Name) -> ServerFolder {
    let raw = unescaped(name.name());
    // INBOX is case-insensitive on the wire; everything else is not.
    let raw = if raw.eq_ignore_ascii_case("INBOX") {
        "INBOX"
    } else {
        raw.as_str()
    };
    let attributes = name.attributes();
    ServerFolder {
        name: raw.to_owned(),
        display_name: display_name(raw),
        delimiter: name.delimiter().map(str::to_owned),
        special_use: attributes.iter().find_map(special_use),
        selectable: !attributes.iter().any(|attribute| match attribute {
            NameAttribute::NoSelect => true,
            NameAttribute::Extension(other) => other.eq_ignore_ascii_case("\\NonExistent"),
            _ => false,
        }),
    }
}

fn special_use(attribute: &NameAttribute<'_>) -> Option<&'static str> {
    match attribute {
        NameAttribute::All => Some("\\All"),
        NameAttribute::Archive => Some("\\Archive"),
        NameAttribute::Drafts => Some("\\Drafts"),
        NameAttribute::Flagged => Some("\\Flagged"),
        NameAttribute::Junk => Some("\\Junk"),
        NameAttribute::Sent => Some("\\Sent"),
        NameAttribute::Trash => Some("\\Trash"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_text_is_extracted_from_a_no_response() {
        assert_eq!(
            server_text(
                "code: None, info: Some(\"[AUTHENTICATIONFAILED] Authentication failed.\")"
            ),
            "[AUTHENTICATIONFAILED] Authentication failed."
        );
        assert_eq!(
            server_text(
                "outcome: Outcome { code: None, information: Some(\"[NONEXISTENT] Mailbox doesn't exist: Stara\") }"
            ),
            "[NONEXISTENT] Mailbox doesn't exist: Stara"
        );
        assert_eq!(server_text("something else"), "something else");
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_goes_silent_is_given_up() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (near, mut far) = tokio::io::duplex(64);
        let mut watched = Watched::with_limit(near, Duration::from_secs(30));
        far.write_all(b"abc").await.unwrap();
        let mut three = [0u8; 3];
        watched.read_exact(&mut three).await.unwrap();

        // Bytes that keep coming, however slowly, keep it alive.
        let slow = tokio::spawn(async move {
            for _ in 0..4 {
                tokio::time::sleep(Duration::from_secs(20)).await;
                far.write_all(b"x").await.unwrap();
            }
            far
        });
        let mut four = [0u8; 4];
        watched.read_exact(&mut four).await.unwrap();
        let _far = slow.await.unwrap();

        let began = Instant::now();
        let error = watched.read_exact(&mut three).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(began.elapsed(), Duration::from_secs(30));

        // Nobody reads the other end: a write that cannot go on gives up too.
        let error = watched.write_all(&[0u8; 1000]).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_quoted_folder_name_loses_its_escapes() {
        assert_eq!(unescaped("Sent Items"), "Sent Items");
        assert_eq!(unescaped(r#"a \"b\" c"#), r#"a "b" c"#);
        assert_eq!(unescaped(r"a\\b"), r"a\b");
        assert_eq!(unescaped(r"a\b\"), r"a\b\");
        // And goes out again as it came in.
        assert_eq!(quote(&unescaped(r#"a \"b\" c"#)).unwrap(), r#""a \"b\" c""#);
    }

    #[test]
    fn folder_names_are_quoted_for_commands() {
        assert_eq!(quote("INBOX").unwrap(), "\"INBOX\"");
        assert_eq!(quote("Sent Items").unwrap(), "\"Sent Items\"");
        assert_eq!(quote("a\"b\\c").unwrap(), "\"a\\\"b\\\\c\"");
        assert!(quote("a\r\nb").is_err());
        assert!(quote("Računi").is_err());
    }

    #[test]
    fn message_id_is_found_in_headers_only() {
        let message = b"From: a@example.com\r\nMESSAGE-ID:\r\n <abc@example.com>\r\n\
            Subject: x\r\n\r\nMessage-ID: <body@example.com>\r\n";
        assert_eq!(message_id(message).as_deref(), Some("<abc@example.com>"));
        assert_eq!(
            message_id(b"Message-Id: <one@x>\nSubject: y\n\nbody").as_deref(),
            Some("<one@x>")
        );
        assert_eq!(
            message_id(b"Subject: none\r\n\r\nMessage-ID: <no@x>\r\n"),
            None
        );
        assert_eq!(message_id(b"Message-ID:   \r\n\r\n"), None);
    }

    #[test]
    fn uid_sets_collapse_runs_into_ranges() {
        assert_eq!(uid_set(&[]), "");
        assert_eq!(uid_set(&[4]), "4");
        assert_eq!(uid_set(&[1, 2, 3, 7, 9, 10]), "1:3,7,9:10");
        assert_eq!(uid_set(&[5, 7]), "5,7");
    }

    #[test]
    fn dates_are_formatted_the_imap_way() {
        assert_eq!(imap_date_time(0), "01-Jan-1970 00:00:00 +0000");
        assert_eq!(imap_date_time(951_782_400), "29-Feb-2000 00:00:00 +0000");
        assert_eq!(imap_date_time(1_795_858_245), "28-Nov-2026 09:30:45 +0000");
        assert_eq!(imap_date_time(1_798_761_599), "31-Dec-2026 23:59:59 +0000");
    }
}

/// The Dovecot container from `dev/docker-compose.yml`, for tests.
#[cfg(test)]
pub(crate) mod test_server {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    pub const HOST: &str = "127.0.0.1";
    pub const STARTTLS_PORT: u16 = 31143;
    pub const TLS_PORT: u16 = 31993;
    /// The container accepts any user name with this password.
    pub const PASSWORD: &str = "tajna123";

    pub fn server(port: u16, security: Security, certificates: CertificateCheck) -> Server {
        Server {
            host: HOST.to_owned(),
            port,
            security,
            certificates,
        }
    }

    pub fn tls() -> Server {
        server(TLS_PORT, Security::Tls, CertificateCheck::AcceptAny)
    }

    /// A user name no other test run has used, so every test starts with a
    /// fresh mailbox.
    pub fn fresh_user(test: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        format!("{test}-{nanos}@example.com")
    }
}

/// Tests against the Dovecot container from `dev/docker-compose.yml`.
/// Run with `cargo test -- --ignored` while it is up.
#[cfg(test)]
mod dovecot_tests {
    use super::test_server::*;
    use super::*;

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn logs_in_over_tls_and_over_starttls() {
        let user = fresh_user("login");
        let over_tls = Connection::connect(&tls(), &user, PASSWORD).await.unwrap();
        over_tls.logout().await.unwrap();

        let starttls = server(
            STARTTLS_PORT,
            Security::StartTls,
            CertificateCheck::AcceptAny,
        );
        let over_starttls = Connection::connect(&starttls, &user, PASSWORD)
            .await
            .unwrap();
        over_starttls.logout().await.unwrap();
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn a_wrong_password_is_reported_as_a_refused_login() {
        let result = Connection::connect(&tls(), &fresh_user("wrong"), "kriva").await;
        assert!(matches!(result, Err(ImapError::LoginRefused(_))));
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn a_self_signed_certificate_is_rejected_unless_allowed() {
        let strict = server(TLS_PORT, Security::Tls, CertificateCheck::Verify);
        let result = Connection::connect(&strict, &fresh_user("cert"), PASSWORD).await;
        assert!(matches!(result, Err(ImapError::Tls(_))));
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn a_pinned_certificate_is_accepted_and_any_other_is_not() {
        let user = fresh_user("pin");
        let strict = server(TLS_PORT, Security::Tls, CertificateCheck::Verify);
        let fingerprint = probe_certificate(&strict).await.unwrap();
        // STARTTLS on the other port presents the same certificate.
        let starttls = server(STARTTLS_PORT, Security::StartTls, CertificateCheck::Verify);
        assert_eq!(probe_certificate(&starttls).await.unwrap(), fingerprint);

        let pinned = server(
            TLS_PORT,
            Security::Tls,
            CertificateCheck::Pinned(fingerprint),
        );
        let connection = Connection::connect(&pinned, &user, PASSWORD).await.unwrap();
        connection.logout().await.unwrap();

        let other = server(
            TLS_PORT,
            Security::Tls,
            CertificateCheck::Pinned(ContentHash::of(b"some other certificate")),
        );
        assert!(matches!(
            Connection::connect(&other, &user, PASSWORD).await,
            Err(ImapError::Tls(_))
        ));

        let plain = server(STARTTLS_PORT, Security::Plain, CertificateCheck::Verify);
        assert!(matches!(
            probe_certificate(&plain).await,
            Err(ImapError::NoCertificate)
        ));
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn the_server_refuses_a_password_sent_without_encryption() {
        let plain = server(STARTTLS_PORT, Security::Plain, CertificateCheck::Verify);
        let result = Connection::connect(&plain, &fresh_user("plain"), PASSWORD).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn nothing_listening_is_a_connect_error() {
        let nowhere = server(1, Security::Tls, CertificateCheck::Verify);
        let result = Connection::connect(&nowhere, "x", "y").await;
        assert!(matches!(result, Err(ImapError::Connect { .. })));
    }

    #[tokio::test]
    #[ignore = "needs the Dovecot test container"]
    async fn lists_folders_with_roles_and_decoded_names() {
        let user = fresh_user("folders");
        let mut connection = Connection::connect(&tls(), &user, PASSWORD).await.unwrap();
        connection
            .create_folder(&mutf7::encode("Računi/Plaćeno"))
            .await
            .unwrap();

        let folders = connection.list_folders().await.unwrap();
        let find = |name: &str| {
            folders
                .iter()
                .find(|folder| folder.display_name == name)
                .unwrap_or_else(|| panic!("{name} not in {folders:#?}"))
        };

        let inbox = find("INBOX");
        assert_eq!(inbox.name, "INBOX");
        assert_eq!(inbox.special_use, None);
        assert!(inbox.selectable);

        let sent = find("Sent");
        assert_eq!(sent.special_use, Some("\\Sent"));
        assert_eq!(sent.delimiter.as_deref(), Some("/"));
        assert_eq!(find("Trash").special_use, Some("\\Trash"));

        let paid = find("Računi/Plaćeno");
        assert_eq!(paid.name, "Ra&AQ0-uni/Pla&AQc-eno");
        assert!(paid.selectable);
        assert_eq!(connection.message_count(&paid.name).await.unwrap(), 0);
        // The parent exists because the child does.
        find("Računi");

        connection.logout().await.unwrap();
    }
}

/// Logging in with a token, against a server made up for the test: the test
/// Dovecot knows only passwords.
#[cfg(test)]
mod token_tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::net::TcpListener;

    use super::*;

    /// Speaks as much IMAP as a login takes and accepts one token.
    async fn serve(listener: TcpListener, accepted: &'static str) -> String {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        write.write_all(b"* OK ready\r\n").await.unwrap();

        let command = lines.next_line().await.unwrap().unwrap();
        let (tag, rest) = command.split_once(' ').unwrap();
        assert_eq!(rest, "AUTHENTICATE XOAUTH2");
        write.write_all(b"+ \r\n").await.unwrap();

        let message = lines.next_line().await.unwrap().unwrap();
        let message = String::from_utf8(STANDARD.decode(message).unwrap()).unwrap();
        if message.ends_with(&format!("auth=Bearer {accepted}\x01\x01")) {
            let done = format!("{tag} OK welcome\r\n");
            write.write_all(done.as_bytes()).await.unwrap();
        } else {
            // The reason, as JSON, and then the wait for an empty line.
            let reason = STANDARD.encode(r#"{"status":"400","schemes":"Bearer"}"#);
            write
                .write_all(format!("+ {reason}\r\n").as_bytes())
                .await
                .unwrap();
            assert_eq!(lines.next_line().await.unwrap().unwrap(), "");
            let done = format!("{tag} NO [AUTHENTICATIONFAILED] Invalid credentials (Failure)\r\n");
            write.write_all(done.as_bytes()).await.unwrap();
        }
        message
    }

    /// Logs a client in, answers its next command with `lines` and no
    /// more, and closes the connection.
    async fn serve_and_hang_up(listener: TcpListener, lines: &'static str) {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut commands = BufReader::new(read).lines();
        write.write_all(b"* OK ready\r\n").await.unwrap();
        let login = commands.next_line().await.unwrap().unwrap();
        let tag = login.split(' ').next().unwrap().to_owned();
        write
            .write_all(format!("{tag} OK welcome\r\n").as_bytes())
            .await
            .unwrap();
        commands.next_line().await.unwrap().unwrap();
        write.write_all(lines.as_bytes()).await.unwrap();
    }

    #[tokio::test]
    async fn a_list_cut_short_by_the_server_is_an_error_and_not_a_short_list() {
        let (listener, server) = listen().await;
        let served = tokio::spawn(serve_and_hang_up(
            listener,
            "* LIST () \"/\" INBOX\r\n* LIST () \"/\" Sent\r\n",
        ));
        let mut connection = Connection::connect(&server, "ana@example.com", "tajna")
            .await
            .unwrap();
        let listed = connection.list_folders().await;
        served.await.unwrap();
        assert!(
            matches!(
                listed,
                Err(ImapError::Command(async_imap::error::Error::ConnectionLost))
            ),
            "{listed:?}"
        );
    }

    async fn listen() -> (TcpListener, Server) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let server = Server {
            host: "127.0.0.1".to_owned(),
            port: listener.local_addr().unwrap().port(),
            security: Security::Plain,
            certificates: CertificateCheck::Verify,
        };
        (listener, server)
    }

    #[tokio::test]
    async fn a_token_logs_in_with_xoauth2() {
        let (listener, server) = listen().await;
        let served = tokio::spawn(serve(listener, "good-token"));
        let login = Login::Token("good-token".to_owned());
        Connection::connect(&server, "ana@example.com", &login)
            .await
            .unwrap();
        assert_eq!(
            served.await.unwrap(),
            "user=ana@example.com\x01auth=Bearer good-token\x01\x01"
        );
    }

    #[tokio::test]
    async fn a_refused_token_is_a_refused_login() {
        let (listener, server) = listen().await;
        let served = tokio::spawn(serve(listener, "good-token"));
        let login = Login::Token("stale-token".to_owned());
        let Err(error) = Connection::connect(&server, "ana@example.com", login).await else {
            panic!("a stale token was accepted");
        };
        assert!(
            matches!(&error, ImapError::LoginRefused(reason) if reason.contains("Invalid credentials")),
            "{error:?}"
        );
        served.await.unwrap();
    }

    #[tokio::test]
    async fn a_token_that_would_forge_the_message_is_not_sent() {
        let (_listener, server) = listen().await;
        // The listener never answers; the refusal comes before anything
        // is sent.
        let login = Login::Token("a\x01auth=Bearer b".to_owned());
        let attempt = Connection::connect(&server, "ana@example.com", login);
        let result = tokio::time::timeout(Duration::from_secs(5), attempt).await;
        assert!(matches!(result, Ok(Err(ImapError::LoginRefused(_)))));
        assert_eq!(
            format!("{:?}", Login::Token("secret".to_owned())),
            "Login::Token"
        );
    }
}
