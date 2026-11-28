//! Finding the IMAP server of an e-mail address.
//!
//! Runs only when the user asks for it. It looks where mail programs look:
//! the configuration the domain publishes for them (Thunderbird's
//! "autoconfig"), then Mozilla's public list of mail providers, and failing
//! both it tries the usual server names to see which one answers. Only the
//! domain of the address is ever sent anywhere, never the address itself.

use std::net::{TcpStream, ToSocketAddrs as _};
use std::time::Duration;

use imapbro_core::archive::Security;

use crate::i18n::t;

const HTTP_TIMEOUT: Duration = Duration::from_secs(6);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
/// Largest configuration file read.
const MAX_BYTES: u64 = 256 * 1024;

/// A server that was found, and where the answer came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// For the user: who said so.
    pub source: &'static str,
}

/// The domain of an address, if it is one that can be looked up.
pub fn domain_of(address: &str) -> Option<String> {
    let (_, domain) = address.trim().rsplit_once('@')?;
    let domain = domain.to_ascii_lowercase();
    is_host_name(&domain).then_some(domain)
}

/// Whether `name` is a plain host name with at least two levels. Anything
/// else has no business in an address we connect to.
fn is_host_name(name: &str) -> bool {
    name.contains('.')
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
}

/// The text between `<name>` and `</name>` in `xml`.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
    let end = xml[start..].find(&format!("</{name}>"))?;
    Some(xml[start..start + end].trim())
}

/// Reads the IMAP server out of a Thunderbird configuration file: the first
/// one with an encrypted connection, as the file lists them by preference.
fn parse_autoconfig(xml: &str, domain: &str) -> Option<(String, u16, Security)> {
    let mut rest = xml;
    while let Some(start) = rest.find("<incomingServer") {
        let block = &rest[start..];
        let end = block.find("</incomingServer>").unwrap_or(block.len());
        let (block, after) = block.split_at(end);
        rest = after.get(1..).unwrap_or("");
        let tag = &block[..block.find('>').unwrap_or(block.len())];
        if !(tag.contains("type=\"imap\"") || tag.contains("type='imap'")) {
            continue;
        }
        let security = match element(block, "socketType") {
            Some("SSL") => Security::Tls,
            Some("STARTTLS") => Security::StartTls,
            _ => continue,
        };
        let host = element(block, "hostname")
            .unwrap_or_default()
            .replace("%EMAILDOMAIN%", domain)
            .to_ascii_lowercase();
        let port = element(block, "port").and_then(|port| port.parse::<u16>().ok());
        if let Some(port) = port.filter(|port| *port > 0)
            && is_host_name(&host)
        {
            return Some((host, port, security));
        }
    }
    None
}

fn fetch_autoconfig(url: &str, domain: &str) -> Option<(String, u16, Security)> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .max_redirects(3)
        .https_only(true)
        .build()
        .into();
    let mut response = agent.get(url).call().ok()?;
    let xml = response
        .body_mut()
        .with_config()
        .limit(MAX_BYTES)
        .read_to_string()
        .ok()?;
    parse_autoconfig(&xml, domain)
}

/// Whether something accepts connections at `host:port`.
fn answers(host: &str, port: u16) -> bool {
    let Ok(addresses) = (host, port).to_socket_addrs() else {
        return false;
    };
    addresses
        .take(2)
        .any(|address| TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).is_ok())
}

/// Looks for the IMAP server of `domain`. Blocks for a few seconds; run it
/// away from the window's thread.
pub fn find(domain: &str) -> Option<Found> {
    if !is_host_name(domain) {
        return None;
    }
    let published = [
        (
            format!("https://autoconfig.{domain}/mail/config-v1.1.xml"),
            t!("settings published by the domain"),
        ),
        (
            format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
            t!("settings published by the domain"),
        ),
        (
            format!("https://autoconfig.thunderbird.net/v1.1/{domain}"),
            t!("Mozilla's list of mail providers"),
        ),
    ];
    let guesses = [
        (format!("imap.{domain}"), 993, Security::Tls),
        (format!("mail.{domain}"), 993, Security::Tls),
        (format!("imap.{domain}"), 143, Security::StartTls),
        (format!("mail.{domain}"), 143, Security::StartTls),
    ];
    // Everything is asked at once; the answers are then taken in order of
    // how much each is worth.
    std::thread::scope(|scope| {
        let published: Vec<_> = published
            .iter()
            .map(|(url, source)| (scope.spawn(|| fetch_autoconfig(url, domain)), *source))
            .collect();
        let guesses: Vec<_> = guesses
            .iter()
            .map(|guess| (scope.spawn(|| answers(&guess.0, guess.1)), guess))
            .collect();
        let mut found = None;
        for (asked, source) in published {
            let answer = asked.join().ok().flatten();
            if found.is_none()
                && let Some((host, port, security)) = answer
            {
                found = Some(Found {
                    host,
                    port,
                    security,
                    source,
                });
            }
        }
        for (asked, (host, port, security)) in guesses {
            let answered = asked.join().unwrap_or(false);
            if found.is_none() && answered {
                found = Some(Found {
                    host: host.clone(),
                    port: *port,
                    security: *security,
                    source: t!("a server that answers at the usual name"),
                });
            }
        }
        found
    })
}

#[cfg(test)]
mod tests {
    use super::{Security, domain_of, find, parse_autoconfig};

    /// Needs the internet, so it only runs when asked for.
    #[test]
    #[ignore]
    fn a_large_provider_is_found_on_the_internet() {
        let found = find("gmail.com").unwrap();
        assert_eq!(
            (found.host.as_str(), found.port, found.security),
            ("imap.gmail.com", 993, Security::Tls)
        );
        assert_eq!(find("nema-takve-domene.invalid"), None);
    }

    #[test]
    fn only_a_real_domain_is_looked_up() {
        assert_eq!(domain_of(" Ana@Primjer.HR ").as_deref(), Some("primjer.hr"));
        assert_eq!(domain_of("ana"), None);
        assert_eq!(domain_of("ana@primjer"), None);
        assert_eq!(domain_of("ana@primjer.hr/put"), None);
        assert_eq!(domain_of("ana@primjer.hr:8080"), None);
        assert_eq!(domain_of("ana@-primjer.hr"), None);
        assert_eq!(domain_of("ana@primjer..hr"), None);
    }

    #[test]
    fn the_first_encrypted_imap_server_of_a_configuration_is_taken() {
        let xml = r#"<?xml version="1.0"?>
            <clientConfig version="1.1"><emailProvider id="primjer.hr">
              <incomingServer type="pop3">
                <hostname>pop.primjer.hr</hostname><port>995</port>
                <socketType>SSL</socketType>
              </incomingServer>
              <incomingServer type="imap">
                <hostname>stari.primjer.hr</hostname><port>143</port>
                <socketType>plain</socketType>
              </incomingServer>
              <incomingServer type="imap">
                <hostname>IMAP.%EMAILDOMAIN%</hostname>
                <port> 993 </port>
                <socketType>SSL</socketType>
                <username>%EMAILADDRESS%</username>
              </incomingServer>
              <incomingServer type="imap">
                <hostname>imap.primjer.hr</hostname><port>143</port>
                <socketType>STARTTLS</socketType>
              </incomingServer>
              <outgoingServer type="smtp"><hostname>smtp.primjer.hr</hostname></outgoingServer>
            </emailProvider></clientConfig>"#;
        assert_eq!(
            parse_autoconfig(xml, "primjer.hr"),
            Some(("imap.primjer.hr".to_owned(), 993, Security::Tls))
        );
        assert_eq!(parse_autoconfig("<html>404</html>", "primjer.hr"), None);
        // A host name that is not one is not offered.
        let odd = r#"<incomingServer type="imap"><hostname>a b/c</hostname>
            <port>993</port><socketType>SSL</socketType></incomingServer>"#;
        assert_eq!(parse_autoconfig(odd, "primjer.hr"), None);
    }
}
