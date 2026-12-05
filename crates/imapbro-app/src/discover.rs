//! Finding the IMAP server of an e-mail address.
//!
//! Runs only when the user asks for it. It looks where mail programs look:
//! the configuration the domain publishes for them (Thunderbird's
//! "autoconfig"), then Mozilla's public list of mail providers, and failing
//! both it tries the usual server names to see which one answers. A domain
//! whose mail is kept by somebody else (Google Workspace, a hosting
//! company) has none of these under its own name, so the domain's MX
//! records are read too, from the computer's own DNS: the provider is then
//! looked up in Mozilla's list by the name of the server that receives the
//! mail, and failing that, that server itself is tried. A provider found
//! that way is believed before the domain's own published settings, which
//! a web hosting company writes for every domain, whoever keeps its mail. Only the domain of
//! the address is ever sent anywhere, never the address itself.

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

/// The servers that receive the mail of `domain`, the preferred first: its
/// MX records, asked of the computer's own DNS.
fn mail_exchangers(domain: &str) -> Vec<String> {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Vec::new();
    };
    runtime.block_on(async {
        let Ok(resolver) =
            hickory_resolver::TokioResolver::builder_tokio().and_then(|builder| builder.build())
        else {
            return Vec::new();
        };
        let asked = resolver.mx_lookup(format!("{domain}."));
        let Ok(Ok(found)) = tokio::time::timeout(CONNECT_TIMEOUT, asked).await else {
            return Vec::new();
        };
        let mut servers: Vec<(u16, String)> = found
            .answers()
            .iter()
            .filter_map(|record| match &record.data {
                hickory_resolver::proto::rr::RData::MX(mx) => Some((
                    mx.preference,
                    mx.exchange
                        .to_utf8()
                        .trim_end_matches('.')
                        .to_ascii_lowercase(),
                )),
                _ => None,
            })
            .filter(|(_, host)| is_host_name(host))
            .collect();
        servers.sort();
        servers.into_iter().map(|(_, host)| host).collect()
    })
}

/// The domains a provider may be listed under, for the server that
/// receives mail: its last two levels and its last three, the shorter
/// first ("alt1.aspmx.l.google.com" is listed as "google.com").
fn provider_names(server: &str) -> Vec<String> {
    let levels: Vec<&str> = server.split('.').collect();
    [2, 3]
        .into_iter()
        .filter(|count| levels.len() > *count)
        .map(|count| levels[levels.len() - count..].join("."))
        .collect()
}

/// What the domain's MX records lead to: the provider behind the server
/// that receives its mail, as Mozilla's list knows it, or else that server
/// itself if it answers where IMAP is. The flag says which: true for a
/// provider that is listed.
fn by_mail_exchanger(domain: &str) -> Option<(Found, bool)> {
    let server = mail_exchangers(domain).into_iter().next()?;
    for name in provider_names(&server) {
        let url = format!("https://autoconfig.thunderbird.net/v1.1/{name}");
        if let Some((host, port, security)) = fetch_autoconfig(&url, domain) {
            let source = t!(
                "Mozilla's list of mail providers, by the server that receives the domain's mail"
            );
            return Some((
                Found {
                    host,
                    port,
                    security,
                    source,
                },
                true,
            ));
        }
    }
    [(993, Security::Tls), (143, Security::StartTls)]
        .into_iter()
        .find(|(port, _)| answers(&server, *port))
        .map(|(port, security)| {
            (
                Found {
                    host: server.clone(),
                    port,
                    security,
                    source: t!("the server that receives the domain's mail"),
                },
                false,
            )
        })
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
        let exchanger = scope.spawn(|| by_mail_exchanger(domain));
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
        // A known provider behind the server that receives the domain's
        // mail is believed before anything else: that is where the mail
        // is. A web hosting company publishes settings for every domain it
        // hosts, naming itself, also for one whose mail is at Google.
        // Then what the domain says of itself; a server that merely
        // answers is last, the domain's own name before the one that
        // receives its mail.
        let exchanger = exchanger.join().ok().flatten();
        if let Some((listed, true)) = &exchanger {
            found = Some(listed.clone());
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
        found.or(exchanger.map(|(server, _)| server))
    })
}

#[cfg(test)]
mod tests {
    use super::{Security, domain_of, find, parse_autoconfig, provider_names};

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

    /// Needs the internet and a domain whose mail somebody else keeps:
    /// `IMAPBRO_TEST_DOMAIN=example.org cargo test -p imapbro-app -- --ignored by_its_mx --nocapture`
    #[test]
    #[ignore]
    fn a_domain_kept_by_a_provider_is_found_by_its_mx() {
        let Ok(domain) = std::env::var("IMAPBRO_TEST_DOMAIN") else {
            return;
        };
        println!("{:?}", super::mail_exchangers(&domain));
        println!("{:?}", find(&domain));
        assert!(find(&domain).is_some());
    }

    #[test]
    fn a_provider_is_looked_for_under_the_last_levels_of_its_server() {
        assert_eq!(
            provider_names("alt1.aspmx.l.google.com"),
            ["google.com", "l.google.com"]
        );
        assert_eq!(provider_names("mail.example.com"), ["example.com"]);
        assert!(provider_names("example.com").is_empty());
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
