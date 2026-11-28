//! Talking to IMAP servers.

pub mod mutf7;

use std::fmt::Debug;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use async_imap::types::{Name, NameAttribute};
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

/// Decodes a folder name as stored in the archive for display.
pub fn display_name(name: &str) -> String {
    mutf7::decode(name).unwrap_or_else(|| name.to_owned())
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send + Debug {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Debug> Stream for T {}
type BoxedStream = Box<dyn Stream>;

/// A logged-in IMAP session.
pub struct Connection {
    session: Session<BoxedStream>,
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

    /// Says goodbye to the server.
    pub async fn logout(mut self) -> Result<()> {
        Ok(self.session.logout().await?)
    }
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
}

/// Tests against the Dovecot container from `dev/docker-compose.yml`.
/// Run with `cargo test -- --ignored` while it is up.
#[cfg(test)]
mod dovecot_tests {
    use super::*;

    const HOST: &str = "127.0.0.1";
    const STARTTLS_PORT: u16 = 31143;
    const TLS_PORT: u16 = 31993;
    /// The container accepts any user name with this password.
    const PASSWORD: &str = "tajna123";

    fn server(port: u16, security: Security, certificates: CertificateCheck) -> Server {
        Server {
            host: HOST.to_owned(),
            port,
            security,
            certificates,
        }
    }

    fn tls() -> Server {
        server(TLS_PORT, Security::Tls, CertificateCheck::AcceptAny)
    }

    /// A user name no other test run has used, so every test starts with a
    /// fresh mailbox.
    fn fresh_user(test: &str) -> String {
        format!("{test}-{}@example.com", crate::archive::now())
    }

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
