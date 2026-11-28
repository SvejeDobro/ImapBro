//! Talking to IMAP servers.

pub mod mutf7;

use std::fmt::Debug;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use async_imap::types::{Fetch, Flag, Name, NameAttribute};
use async_imap::{Client, Session};
use futures_util::TryStreamExt;
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::{self, CryptoProvider};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{self, ClientConfig, DigitallySignedStruct, SignatureScheme};

use crate::archive::Security;

/// Time allowed for connecting, the TLS handshake and logging in together.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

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
    #[error("IMAP command failed")]
    Command(#[from] async_imap::error::Error),
}

/// Whether the server's TLS certificate has to be valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CertificateCheck {
    /// The certificate must be trusted by the operating system and match the
    /// host name.
    #[default]
    Verify,
    /// Any certificate is accepted. The connection is encrypted but the server
    /// is not authenticated; only on the user's explicit request.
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

/// A logged-in IMAP session.
pub struct Connection {
    pub(crate) session: Session<BoxedStream>,
}

impl Connection {
    /// Connects to the server and logs in.
    pub async fn connect(server: &Server, username: &str, password: &str) -> Result<Self> {
        let attempt = Self::connect_inner(server, username, password);
        match tokio::time::timeout(CONNECT_TIMEOUT, attempt).await {
            Ok(result) => result,
            Err(_) => Err(ImapError::Timeout {
                host: server.host.clone(),
                port: server.port,
            }),
        }
    }

    async fn connect_inner(server: &Server, username: &str, password: &str) -> Result<Self> {
        let tcp = TcpStream::connect((server.host.as_str(), server.port))
            .await
            .map_err(|source| ImapError::Connect {
                host: server.host.clone(),
                port: server.port,
                source,
            })?;

        let client = match server.security {
            Security::Tls => {
                let tls = secure(tcp, server).await?;
                let mut client = Client::new(Box::new(tls) as BoxedStream);
                read_greeting(&mut client).await?;
                client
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
                let tls = secure(plain.into_inner(), server).await?;
                Client::new(Box::new(tls) as BoxedStream)
            }
            Security::Plain => {
                let mut client = Client::new(Box::new(tcp) as BoxedStream);
                read_greeting(&mut client).await?;
                client
            }
        };

        let session = client
            .login(username, password)
            .await
            .map_err(|(error, _)| match error {
                async_imap::error::Error::No(reason) => {
                    ImapError::LoginRefused(server_text(&reason).to_owned())
                }
                other => ImapError::Command(other),
            })?;
        Ok(Self { session })
    }

    /// Lists every folder of the account.
    pub async fn list_folders(&mut self) -> Result<Vec<ServerFolder>> {
        let names: Vec<Name> = self
            .session
            .list(Some(""), Some("*"))
            .await?
            .try_collect()
            .await?;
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
        let fetches: Vec<Fetch> = self
            .session
            .uid_fetch("1:*", "(UID FLAGS RFC822.SIZE)")
            .await?
            .try_collect()
            .await?;
        let mut messages: Vec<RemoteMessage> = fetches
            .iter()
            .filter_map(|fetch| {
                Some(RemoteMessage {
                    uid: fetch.uid?,
                    flags: flags_of(fetch),
                    size: fetch.size.unwrap_or(0),
                })
            })
            .collect();
        messages.sort_by_key(|message| message.uid);
        messages.dedup_by_key(|message| message.uid);
        Ok(messages)
    }

    /// Fetches whole messages from the open folder without marking them as
    /// read. UIDs that no longer exist are simply absent from the result.
    pub async fn fetch_messages(&mut self, uids: &[u32]) -> Result<Vec<FetchedMessage>> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let fetches: Vec<Fetch> = self
            .session
            .uid_fetch(uid_set(uids), "(UID FLAGS INTERNALDATE BODY.PEEK[])")
            .await?
            .try_collect()
            .await?;
        Ok(fetches
            .iter()
            .filter_map(|fetch| {
                Some(FetchedMessage {
                    uid: fetch.uid?,
                    flags: flags_of(fetch),
                    internal_date: fetch.internal_date().map(|date| date.timestamp()),
                    raw: fetch.body()?.to_vec(),
                })
            })
            .collect())
    }

    /// Adds a message to a folder with the given flags and received date.
    pub async fn append(
        &mut self,
        folder: &str,
        flags: &[String],
        internal_date: Option<i64>,
        raw: &[u8],
    ) -> Result<()> {
        let flags = format!("({})", flags.join(" "));
        let date = internal_date.map(|date| format!("\"{}\"", imap_date_time(date)));
        Ok(self
            .session
            .append(folder, Some(&flags), date.as_deref(), raw)
            .await?)
    }

    /// Says goodbye to the server.
    pub async fn logout(mut self) -> Result<()> {
        Ok(self.session.logout().await?)
    }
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
/// response, which looks like `code: None, info: Some("...")`.
fn server_text(reason: &str) -> &str {
    reason
        .split_once("info: Some(\"")
        .and_then(|(_, rest)| rest.strip_suffix("\")"))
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

async fn secure(
    tcp: TcpStream,
    server: &Server,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let provider = Arc::new(crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(ImapError::TlsSetup)?;
    let config = match server.certificates {
        CertificateCheck::Verify => builder
            .with_platform_verifier()
            .map_err(ImapError::TlsSetup)?
            .with_no_client_auth(),
        CertificateCheck::AcceptAny => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate(provider)))
            .with_no_client_auth(),
    };
    let name = ServerName::try_from(server.host.clone())
        .map_err(|_| ImapError::InvalidHostName(server.host.clone()))?;
    TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .map_err(ImapError::Tls)
}

/// Accepts whatever certificate the server presents, while still checking
/// that the server holds the matching private key.
#[derive(Debug)]
struct AcceptAnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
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
            &self.0.signature_verification_algorithms,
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
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn server_folder(name: &Name) -> ServerFolder {
    let raw = name.name();
    // INBOX is case-insensitive on the wire; everything else is not.
    let raw = if raw.eq_ignore_ascii_case("INBOX") {
        "INBOX"
    } else {
        raw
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
        assert_eq!(server_text("something else"), "something else");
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
