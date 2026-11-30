//! Signing in to a mailbox through its provider's own page (OAuth 2.0), for
//! providers that no longer take a password over IMAP.
//!
//! The user signs in in the system browser; this program never sees the
//! password. The browser is sent back to a port on this machine with a
//! one-time code ([`Flow`]), which is exchanged for two tokens: an access
//! token, good for about an hour and used to log in to IMAP
//! ([`crate::imap::Login::Token`]), and a refresh token, kept in the system
//! credential store, from which new access tokens are made
//! ([`login_for`]). Nothing but this machine and the provider takes part.
//!
//! Requests to the provider block for as long as the network takes; call
//! them away from a window's thread.

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::archive::{Account, AuthKind};
use crate::credentials::{self, CredentialError};
use crate::imap::Login;

/// Time allowed for one request to the provider.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the browser is waited for before the sign-in is given up.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(600);
/// Time a connection from the browser has to say what it wants.
const BROWSER_TIMEOUT: Duration = Duration::from_secs(5);
/// More than any token answer needs.
const MAX_ANSWER: u64 = 64 * 1024;

/// Environment variables naming this program's registration with Google,
/// and the file that holds it otherwise.
const GOOGLE_ID_VARIABLE: &str = "IMAPBRO_GOOGLE_CLIENT_ID";
const GOOGLE_SECRET_VARIABLE: &str = "IMAPBRO_GOOGLE_CLIENT_SECRET";
const GOOGLE_FILE_VARIABLE: &str = "IMAPBRO_GOOGLE_OAUTH";
const GOOGLE_FILE: &str = "google-oauth.json";
/// The registration a release is built with, if its builder set these two
/// when compiling. They are not in the repository.
const BUILT_IN_GOOGLE_ID: Option<&str> = option_env!("IMAPBRO_BUILD_GOOGLE_CLIENT_ID");
const BUILT_IN_GOOGLE_SECRET: Option<&str> = option_env!("IMAPBRO_BUILD_GOOGLE_CLIENT_SECRET");

pub type Result<T> = std::result::Result<T, OAuthError>;

#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    #[error("signing in through a web page is not known for {0}")]
    UnknownProvider(String),
    #[error("this program has no registration with the provider to sign in with")]
    NoClient,
    #[error("the account is not signed in")]
    NotSignedIn,
    #[error("cannot wait for the browser on this computer")]
    Listen(#[source] std::io::Error),
    #[error("the sign-in was cancelled")]
    Cancelled,
    #[error("the sign-in was not finished in time")]
    TimedOut,
    #[error("the sign-in was not allowed: {0}")]
    Denied(String),
    /// The provider no longer honours the refresh token: the user withdrew
    /// the permission, changed the password, or the token ran out.
    #[error("the sign-in is no longer valid; sign in again ({0})")]
    Expired(String),
    #[error("the provider refused: {0}")]
    Refused(String),
    #[error("cannot reach the provider: {0}")]
    Http(String),
    #[error("the provider's answer cannot be understood")]
    BadAnswer,
    #[error(transparent)]
    Credentials(#[from] CredentialError),
}

/// Where a provider signs users in and what is asked of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    /// The page the browser is sent to.
    pub authorize_url: String,
    /// Where codes and refresh tokens are exchanged.
    pub token_url: String,
    /// The permission asked for: all of IMAP needs all of the mailbox.
    pub scope: String,
}

impl Provider {
    pub fn google() -> Self {
        // A test's stand-in for Google, on this machine.
        #[cfg(feature = "test-hooks")]
        if let Ok(stand_in) = std::env::var("IMAPBRO_TEST_GOOGLE") {
            return Self {
                authorize_url: format!("{stand_in}/auth"),
                token_url: format!("{stand_in}/token"),
                scope: "https://mail.google.com/".to_owned(),
            };
        }
        Self {
            authorize_url: "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
            token_url: "https://oauth2.googleapis.com/token".to_owned(),
            scope: "https://mail.google.com/".to_owned(),
        }
    }

    /// The provider that signs in the mailboxes of an IMAP server, if this
    /// program knows one.
    pub fn for_host(host: &str) -> Option<Self> {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        matches!(host.as_str(), "imap.gmail.com" | "imap.googlemail.com").then(Self::google)
    }
}

/// Whether `host` is a server of Microsoft 365 or Outlook.com. Those take
/// no password over IMAP, only Microsoft's own sign-in, which this program
/// does not have yet; whoever adds an account says so instead of trying.
pub fn is_microsoft(host: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    [
        "office365.com",
        "outlook.com",
        "hotmail.com",
        "live.com",
        "msn.com",
    ]
    .iter()
    .any(|domain| {
        host.strip_suffix(domain)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// This program's registration with a provider. For a desktop program the
/// "secret" is not one: it ships with the program. What protects the user is
/// that the code only ever goes to this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    pub id: String,
    pub secret: Option<String>,
}

impl Client {
    /// The registration with Google: from the environment, or else from
    /// `google-oauth.json` beside the app's settings, or else the one this
    /// program was built with. That file may be the one Google's console
    /// offers for download, as it is.
    pub fn google() -> Option<Self> {
        if let Ok(id) = std::env::var(GOOGLE_ID_VARIABLE)
            && !id.trim().is_empty()
        {
            return Some(Self {
                id: id.trim().to_owned(),
                secret: std::env::var(GOOGLE_SECRET_VARIABLE)
                    .ok()
                    .map(|secret| secret.trim().to_owned())
                    .filter(|secret| !secret.is_empty()),
            });
        }
        std::fs::read(google_file())
            .ok()
            .and_then(|json| Self::parse(&json))
            .or_else(|| Self::built_in(BUILT_IN_GOOGLE_ID, BUILT_IN_GOOGLE_SECRET))
    }

    fn built_in(id: Option<&str>, secret: Option<&str>) -> Option<Self> {
        let id = id.map(str::trim).filter(|id| !id.is_empty())?;
        Some(Self {
            id: id.to_owned(),
            secret: secret
                .map(str::trim)
                .filter(|secret| !secret.is_empty())
                .map(str::to_owned),
        })
    }

    /// The registration for the mailboxes of `host`.
    pub fn for_host(host: &str) -> Option<Self> {
        Provider::for_host(host).and_then(|_| Self::google())
    }

    /// Reads `{"client_id": …, "client_secret": …}`, bare or inside the
    /// `installed` object of the file Google's console writes.
    fn parse(json: &[u8]) -> Option<Self> {
        #[derive(Deserialize)]
        struct Registration {
            client_id: String,
            client_secret: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum File {
            Downloaded { installed: Registration },
            Bare(Registration),
        }
        let (File::Downloaded {
            installed: registration,
        }
        | File::Bare(registration)) = serde_json::from_slice(json).ok()?;
        let id = registration.client_id.trim().to_owned();
        (!id.is_empty()).then(|| Self {
            id,
            secret: registration
                .client_secret
                .map(|secret| secret.trim().to_owned())
                .filter(|secret| !secret.is_empty()),
        })
    }
}

fn google_file() -> PathBuf {
    if let Some(path) = std::env::var_os(GOOGLE_FILE_VARIABLE) {
        return PathBuf::from(path);
    }
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("ImapBro").join(GOOGLE_FILE)
}

/// What the provider hands out.
#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    /// Logs in to IMAP for a while.
    pub access: String,
    /// Makes new access tokens. Given at sign-in, and again later only if
    /// the provider replaces it.
    pub refresh: Option<String>,
}

// Tokens are secrets: they must not reach a log through `{:?}`.
impl std::fmt::Debug for Tokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Tokens")
            .field("refresh", &self.refresh.is_some())
            .finish_non_exhaustive()
    }
}

/// What the browser shows once it has come back: two whole HTML documents.
/// The ones here are plain and English; a program with a look and a
/// language of its own brings its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pages {
    /// The sign-in worked.
    pub done: String,
    /// It was refused or given up on the provider's page.
    pub failed: String,
}

impl Default for Pages {
    fn default() -> Self {
        Self {
            done: plain_page("You are signed in. You can close this page and return to ImapBro."),
            failed: plain_page(
                "The sign-in was not completed. You can close this page and return to ImapBro.",
            ),
        }
    }
}

/// A sign-in under way: the page to open, and the port the browser comes
/// back to.
pub struct Flow {
    listener: TcpListener,
    pages: Pages,
    provider: Provider,
    client: Client,
    redirect: String,
    state: String,
    verifier: String,
    url: String,
}

impl Flow {
    /// Prepares a sign-in. `hint` is the address the user means to sign in
    /// with, so that the provider's page starts from it.
    pub fn start(provider: Provider, client: Client, hint: Option<&str>) -> Result<Self> {
        // Only this machine can reach the port, and the system picks it.
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(OAuthError::Listen)?;
        let port = listener.local_addr().map_err(OAuthError::Listen)?.port();
        listener.set_nonblocking(true).map_err(OAuthError::Listen)?;
        let redirect = format!("http://127.0.0.1:{port}");
        let state = random_text()?;
        // PKCE: the code is worthless to anyone who has not got the verifier.
        let verifier = random_text()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

        let mut query = form_urlencoded::Serializer::new(String::new());
        query
            .append_pair("client_id", &client.id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("response_type", "code")
            .append_pair("scope", &provider.scope)
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            // Both are needed for a refresh token every time, not only the
            // first time this user signs in.
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent");
        if let Some(hint) = hint.filter(|hint| !hint.trim().is_empty()) {
            query.append_pair("login_hint", hint.trim());
        }
        let url = format!("{}?{}", provider.authorize_url, query.finish());
        Ok(Self {
            listener,
            pages: Pages::default(),
            provider,
            client,
            redirect,
            state,
            verifier,
            url,
        })
    }

    /// Shows these in the browser at the end instead of the plain pages.
    pub fn pages(mut self, pages: Pages) -> Self {
        self.pages = pages;
        self
    }

    /// The page to open in the user's browser.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Waits for the browser to come back and exchanges what it brings for
    /// tokens. `cancelled` is asked a few times a second.
    pub fn finish(self, cancelled: &dyn Fn() -> bool) -> Result<Tokens> {
        let started = Instant::now();
        let code = loop {
            if cancelled() {
                return Err(OAuthError::Cancelled);
            }
            if started.elapsed() > SIGN_IN_TIMEOUT {
                return Err(OAuthError::TimedOut);
            }
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Some(answer) = self.receive(stream) {
                        break answer?;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(error) => return Err(OAuthError::Listen(error)),
            }
        };
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("code_verifier", self.verifier.as_str()),
            ("redirect_uri", self.redirect.as_str()),
            ("client_id", self.client.id.as_str()),
        ];
        if let Some(secret) = &self.client.secret {
            form.push(("client_secret", secret));
        }
        let tokens = ask(&self.provider.token_url, &form)?;
        if tokens.refresh.is_none() {
            // Without it the sign-in would last an hour.
            return Err(OAuthError::BadAnswer);
        }
        Ok(tokens)
    }

    /// Reads one request from the browser and answers it. `None` if it was
    /// not the provider's redirect (a browser also asks for an icon), so the
    /// wait goes on.
    fn receive(&self, stream: TcpStream) -> Option<Result<String>> {
        // An accepted socket may inherit the listener's non-blocking mode.
        stream.set_nonblocking(false).ok()?;
        stream.set_read_timeout(Some(BROWSER_TIMEOUT)).ok()?;
        stream.set_write_timeout(Some(BROWSER_TIMEOUT)).ok()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        std::io::Read::take(&mut reader, 16 * 1024)
            .read_line(&mut line)
            .ok()?;
        let mut stream = reader.into_inner();

        // "GET /?code=…&state=… HTTP/1.1"
        let mut words = line.split_whitespace();
        let target = match (words.next(), words.next()) {
            (Some("GET"), Some(target)) => target,
            _ => {
                respond(
                    &mut stream,
                    "400 Bad Request",
                    &plain_page("Not understood."),
                );
                return None;
            }
        };
        let query = match target.split_once('?') {
            Some(("/", query)) => query,
            _ => {
                respond(&mut stream, "404 Not Found", &plain_page("Nothing here."));
                return None;
            }
        };
        let mut code = None;
        let mut state = None;
        let mut error = None;
        for (name, value) in form_urlencoded::parse(query.as_bytes()) {
            match name.as_ref() {
                "code" => code = Some(value.into_owned()),
                "state" => state = Some(value.into_owned()),
                "error" => error = Some(value.into_owned()),
                _ => {}
            }
        }
        // Whoever does not know the state did not come from the page this
        // sign-in opened.
        if state.as_deref() != Some(self.state.as_str()) {
            respond(
                &mut stream,
                "400 Bad Request",
                &plain_page("Not understood."),
            );
            return None;
        }
        match (code, error) {
            (Some(code), None) => {
                respond(&mut stream, "200 OK", &self.pages.done);
                Some(Ok(code))
            }
            (_, error) => {
                respond(&mut stream, "200 OK", &self.pages.failed);
                Some(Err(OAuthError::Denied(
                    error.unwrap_or_else(|| "no code was given".to_owned()),
                )))
            }
        }
    }
}

/// A page of one sentence. `text` is ours, never the browser's.
fn plain_page(text: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>ImapBro</title></head>\
         <body style=\"font-family:sans-serif;margin:4em auto;max-width:32em\">\
         <h2>ImapBro</h2><p>{text}</p></body></html>"
    )
}

fn respond(stream: &mut TcpStream, status: &str, page: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    let _ = stream.flush();
}

/// 32 random bytes as text that is safe in a URL.
fn random_text() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| OAuthError::Listen(std::io::Error::other(error.to_string())))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Makes a new access token from a refresh token.
pub fn refresh(provider: &Provider, client: &Client, refresh_token: &str) -> Result<Tokens> {
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("client_id", client.id.as_str()),
    ];
    if let Some(secret) = &client.secret {
        form.push(("client_secret", secret));
    }
    ask(&provider.token_url, &form)
}

/// Posts a form to the token endpoint and reads the tokens it answers with.
fn ask(url: &str, form: &[(&str, &str)]) -> Result<Tokens> {
    #[derive(Deserialize)]
    struct Answer {
        access_token: Option<String>,
        refresh_token: Option<String>,
        error: Option<String>,
        error_description: Option<String>,
    }

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .max_redirects(0)
        // A refusal comes with a status of 400 and its reason in the body.
        .http_status_as_error(false)
        .build()
        .into();
    // The error's text is kept, never the request: that holds secrets.
    let mut response = agent
        .post(url)
        .send_form(form.iter().copied())
        .map_err(|error| OAuthError::Http(error.to_string()))?;
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_ANSWER)
        .read_to_string()
        .map_err(|error| OAuthError::Http(error.to_string()))?;
    let answer: Answer = serde_json::from_str(&body).map_err(|_| OAuthError::BadAnswer)?;

    if let Some(error) = answer.error {
        let reason = match answer.error_description {
            Some(description) if !description.is_empty() => format!("{error}: {description}"),
            _ => error.clone(),
        };
        return Err(if error == "invalid_grant" {
            OAuthError::Expired(reason)
        } else {
            OAuthError::Refused(reason)
        });
    }
    Ok(Tokens {
        access: answer
            .access_token
            .filter(|token| !token.is_empty())
            .ok_or(OAuthError::BadAnswer)?,
        refresh: answer.refresh_token.filter(|token| !token.is_empty()),
    })
}

/// What an account logs in to its server with: its stored password, or an
/// access token made now from its stored sign-in. `None` if nothing is
/// stored for it.
pub fn login_for(account: &Account) -> Result<Option<Login>> {
    match account.auth {
        AuthKind::Password | AuthKind::Local => {
            Ok(
                credentials::load_password(&account.host, account.port, &account.username)?
                    .map(Login::Password),
            )
        }
        AuthKind::OAuth2 => {
            let provider = Provider::for_host(&account.host)
                .ok_or_else(|| OAuthError::UnknownProvider(account.host.clone()))?;
            let Some(stored) =
                credentials::load_token(&account.host, account.port, &account.username)?
            else {
                return Ok(None);
            };
            let client = Client::for_host(&account.host).ok_or(OAuthError::NoClient)?;
            let tokens = refresh(&provider, &client, &stored)?;
            if let Some(replaced) = &tokens.refresh
                && *replaced != stored
            {
                credentials::store_token(&account.host, account.port, &account.username, replaced)?;
            }
            Ok(Some(Login::Token(tokens.access)))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn the_servers_of_microsoft_are_known_and_no_others() {
        for host in [
            "outlook.office365.com",
            "Outlook.Office365.com.",
            "imap-mail.outlook.com",
            "mail.hotmail.com",
            "outlook.com",
        ] {
            assert!(is_microsoft(host), "{host}");
        }
        for host in [
            "imap.gmail.com",
            "mail.example.com",
            "notoutlook.com",
            "outlook.com.example.org",
            "",
        ] {
            assert!(!is_microsoft(host), "{host}");
        }
    }

    /// A token endpoint that answers one request with `answer` and hands
    /// the form it was sent to the test.
    fn token_endpoint(
        status: &'static str,
        answer: &'static str,
    ) -> (String, mpsc::Receiver<Vec<(String, String)>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!(
            "http://127.0.0.1:{}/token",
            listener.local_addr().unwrap().port()
        );
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end().to_ascii_lowercase();
                if line.is_empty() {
                    break;
                }
                if let Some(value) = line.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let form = form_urlencoded::parse(&body).into_owned().collect();
            let mut stream = reader.into_inner();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            )
            .unwrap();
            let _ = sender.send(form);
        });
        (url, receiver)
    }

    fn provider(token_url: String) -> Provider {
        Provider {
            authorize_url: "https://provider.example/auth".to_owned(),
            token_url,
            scope: "https://mail.google.com/".to_owned(),
        }
    }

    fn client() -> Client {
        Client {
            id: "an-id".to_owned(),
            secret: Some("not-a-secret".to_owned()),
        }
    }

    fn value<'a>(pairs: &'a [(String, String)], name: &str) -> &'a str {
        pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or_else(|| panic!("{name} is missing"))
    }

    /// What a browser does: one GET, the whole answer read.
    fn browse(redirect: &str, target: &str) -> String {
        let address = redirect.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(address).unwrap();
        write!(stream, "GET {target} HTTP/1.1\r\nHost: {address}\r\n\r\n").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }

    fn asked(flow: &Flow) -> Vec<(String, String)> {
        let (_, query) = flow.url().split_once('?').unwrap();
        form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect()
    }

    #[test]
    fn a_sign_in_ends_with_tokens_and_proves_itself_with_the_verifier() {
        let (token_url, form) = token_endpoint(
            "200 OK",
            r#"{"access_token":"an-access-token","refresh_token":"a-refresh-token","expires_in":3599}"#,
        );
        let flow = Flow::start(provider(token_url), client(), Some("ana@example.com")).unwrap();
        assert!(flow.url().starts_with("https://provider.example/auth?"));
        let asked = asked(&flow);
        assert_eq!(value(&asked, "client_id"), "an-id");
        assert_eq!(value(&asked, "response_type"), "code");
        assert_eq!(value(&asked, "scope"), "https://mail.google.com/");
        assert_eq!(value(&asked, "access_type"), "offline");
        assert_eq!(value(&asked, "login_hint"), "ana@example.com");
        assert_eq!(value(&asked, "code_challenge_method"), "S256");
        let redirect = value(&asked, "redirect_uri").to_owned();
        assert!(redirect.starts_with("http://127.0.0.1:"));
        // The secret is for the token endpoint, never for the browser.
        assert!(!flow.url().contains("not-a-secret"));

        let state = value(&asked, "state").to_owned();
        let browser = std::thread::spawn({
            let redirect = redirect.clone();
            move || {
                // A browser's own requests and a stranger's are passed by.
                assert!(browse(&redirect, "/favicon.ico").starts_with("HTTP/1.1 404"));
                assert!(
                    browse(&redirect, "/?code=stolen&state=guessed").starts_with("HTTP/1.1 400")
                );
                browse(&redirect, &format!("/?state={state}&code=the%2Fcode"))
            }
        });
        let tokens = flow.finish(&|| false).unwrap();
        assert!(browser.join().unwrap().contains("You are signed in"));
        assert_eq!(tokens.access, "an-access-token");
        assert_eq!(tokens.refresh.as_deref(), Some("a-refresh-token"));
        assert!(!format!("{tokens:?}").contains("token-"));
        assert!(!format!("{tokens:?}").contains("an-access-token"));

        let form = form.recv().unwrap();
        assert_eq!(value(&form, "grant_type"), "authorization_code");
        assert_eq!(value(&form, "code"), "the/code");
        assert_eq!(value(&form, "redirect_uri"), redirect);
        assert_eq!(value(&form, "client_id"), "an-id");
        assert_eq!(value(&form, "client_secret"), "not-a-secret");
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(value(&form, "code_verifier")));
        assert_eq!(value(&asked, "code_challenge"), challenge);
    }

    #[test]
    fn a_refused_sign_in_says_so() {
        let flow = Flow::start(
            provider("http://127.0.0.1:9/token".to_owned()),
            client(),
            None,
        )
        .unwrap()
        .pages(Pages {
            done: "<p>gotovo</p>".to_owned(),
            failed: "<p>The sign-in was not completed, in our own words</p>".to_owned(),
        });
        let asked = asked(&flow);
        assert!(!asked.iter().any(|(name, _)| name == "login_hint"));
        let redirect = value(&asked, "redirect_uri").to_owned();
        let state = value(&asked, "state").to_owned();
        let browser = std::thread::spawn(move || {
            browse(&redirect, &format!("/?error=access_denied&state={state}"))
        });
        let error = flow.finish(&|| false).unwrap_err();
        assert!(matches!(&error, OAuthError::Denied(reason) if reason == "access_denied"));
        assert!(browser.join().unwrap().contains("was not completed"));
    }

    #[test]
    fn a_sign_in_can_be_cancelled() {
        let flow = Flow::start(
            provider("http://127.0.0.1:9/token".to_owned()),
            client(),
            None,
        )
        .unwrap();
        assert!(matches!(
            flow.finish(&|| true).unwrap_err(),
            OAuthError::Cancelled
        ));
    }

    #[test]
    fn a_refresh_token_makes_an_access_token() {
        let (token_url, form) = token_endpoint("200 OK", r#"{"access_token":"fresh"}"#);
        let tokens = refresh(&provider(token_url), &client(), "kept").unwrap();
        assert_eq!(tokens.access, "fresh");
        assert_eq!(tokens.refresh, None);
        let form = form.recv().unwrap();
        assert_eq!(value(&form, "grant_type"), "refresh_token");
        assert_eq!(value(&form, "refresh_token"), "kept");
        assert_eq!(value(&form, "client_secret"), "not-a-secret");
    }

    #[test]
    fn a_withdrawn_sign_in_is_told_from_other_refusals() {
        let (token_url, _form) = token_endpoint(
            "400 Bad Request",
            r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#,
        );
        let error = refresh(&provider(token_url), &client(), "kept").unwrap_err();
        assert!(
            matches!(&error, OAuthError::Expired(reason) if reason.contains("expired or revoked"))
        );

        let (token_url, _form) =
            token_endpoint("401 Unauthorized", r#"{"error":"invalid_client"}"#);
        let error = refresh(&provider(token_url), &client(), "kept").unwrap_err();
        assert!(matches!(&error, OAuthError::Refused(reason) if reason == "invalid_client"));

        let (token_url, _form) = token_endpoint("200 OK", "<html>not json</html>");
        let error = refresh(&provider(token_url), &client(), "kept").unwrap_err();
        assert!(matches!(error, OAuthError::BadAnswer));
    }

    #[test]
    fn the_registration_is_read_bare_or_as_downloaded() {
        let downloaded = br#"{"installed":{"client_id":" abc.apps.googleusercontent.com ",
            "project_id":"x","client_secret":"s3","redirect_uris":["http://localhost"]}}"#;
        assert_eq!(
            Client::parse(downloaded),
            Some(Client {
                id: "abc.apps.googleusercontent.com".to_owned(),
                secret: Some("s3".to_owned()),
            })
        );
        assert_eq!(
            Client::parse(br#"{"client_id":"abc"}"#),
            Some(Client {
                id: "abc".to_owned(),
                secret: None,
            })
        );
        assert_eq!(Client::parse(br#"{"client_id":"  "}"#), None);
        assert_eq!(
            Client::built_in(Some(" abc "), Some("")),
            Some(Client {
                id: "abc".to_owned(),
                secret: None,
            })
        );
        assert_eq!(Client::built_in(None, Some("s")), None);
        assert_eq!(Client::built_in(Some(" "), None), None);
        assert_eq!(Client::parse(b"not json"), None);
    }

    #[test]
    fn only_known_hosts_have_a_provider() {
        assert_eq!(
            Provider::for_host("IMAP.Gmail.com."),
            Some(Provider::google())
        );
        assert_eq!(
            Provider::for_host("imap.googlemail.com"),
            Some(Provider::google())
        );
        assert_eq!(Provider::for_host("mail.example.com"), None);
        assert_eq!(Provider::for_host("imap.gmail.com.example.com"), None);
    }
}
