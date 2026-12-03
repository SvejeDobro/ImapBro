//! Account passwords, kept in the operating system's credential store
//! (Windows Credential Manager, macOS Keychain, Secret Service) and nowhere
//! else: never in the archive, never in logs.
//!
//! A password belongs to a mailbox on a server, not to an archive, so two
//! archives of the same mailbox share one stored password.
//!
//! A mailbox signed in to through its provider's page (`oauth`) has a
//! refresh token instead. It is kept under an entry of its own, so that it
//! is never taken for a password or the other way round.

use keyring::Entry;

const SERVICE: &str = "ImapBro";

#[derive(Debug, thiserror::Error)]
#[error("cannot use the system credential store")]
pub struct CredentialError(#[from] keyring::Error);

pub type Result<T> = std::result::Result<T, CredentialError>;

fn entry(host: &str, port: u16, username: &str) -> Result<Entry> {
    Ok(Entry::new(SERVICE, &format!("{username}@{host}:{port}"))?)
}

pub fn store_password(host: &str, port: u16, username: &str, password: &str) -> Result<()> {
    Ok(entry(host, port, username)?.set_password(password)?)
}

/// Returns the stored password, or `None` if there is none.
pub fn load_password(host: &str, port: u16, username: &str) -> Result<Option<String>> {
    match entry(host, port, username)?.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Removes the stored password. Not having one is not an error.
pub fn delete_password(host: &str, port: u16, username: &str) -> Result<()> {
    match entry(host, port, username)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn token_entry(host: &str, port: u16, username: &str) -> Result<Entry> {
    Ok(Entry::new(
        SERVICE,
        &format!("{username}@{host}:{port} (OAuth2)"),
    )?)
}

/// Keeps the refresh token of a mailbox signed in to through its provider.
pub fn store_token(host: &str, port: u16, username: &str, token: &str) -> Result<()> {
    Ok(token_entry(host, port, username)?.set_password(token)?)
}

/// Returns the stored refresh token, or `None` if there is none.
pub fn load_token(host: &str, port: u16, username: &str) -> Result<Option<String>> {
    match token_entry(host, port, username)?.get_password() {
        Ok(token) => Ok(Some(token)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Removes the stored refresh token. Not having one is not an error.
pub fn delete_token(host: &str, port: u16, username: &str) -> Result<()> {
    match token_entry(host, port, username)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// The entry the license is kept under. A build with the test hooks never
/// touches the user's own: it uses the entry `IMAPBRO_TEST_LICENSE` names,
/// or one of its own.
fn license_entry() -> Result<Entry> {
    #[cfg(feature = "test-hooks")]
    let name =
        std::env::var("IMAPBRO_TEST_LICENSE").unwrap_or_else(|_| "License (test build)".to_owned());
    #[cfg(not(feature = "test-hooks"))]
    let name = "License".to_owned();
    Ok(Entry::new(SERVICE, &name)?)
}

/// Keeps what `license` knows about this computer's license key.
pub fn store_license(license: &str) -> Result<()> {
    Ok(license_entry()?.set_password(license)?)
}

/// Returns what was kept about the license, or `None` if there is nothing.
pub fn load_license() -> Result<Option<String>> {
    match license_entry()?.get_password() {
        Ok(license) => Ok(Some(license)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Removes what was kept about the license. Not having it is not an error.
pub fn delete_license() -> Result<()> {
    match license_entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "writes to the real system credential store"]
    fn a_password_can_be_stored_read_and_removed() {
        let (host, port, user) = ("imapbro-test.invalid", 993, "imapbro-test");
        delete_password(host, port, user).unwrap();
        assert_eq!(load_password(host, port, user).unwrap(), None);

        store_password(host, port, user, "lozinka š&đ").unwrap();
        assert_eq!(
            load_password(host, port, user).unwrap().as_deref(),
            Some("lozinka š&đ")
        );

        delete_password(host, port, user).unwrap();
        assert_eq!(load_password(host, port, user).unwrap(), None);
    }

    #[test]
    #[ignore = "writes to the real system credential store"]
    fn a_token_is_kept_apart_from_a_password() {
        let (host, port, user) = ("imapbro-test.invalid", 993, "imapbro-token-test");
        delete_token(host, port, user).unwrap();
        delete_password(host, port, user).unwrap();

        store_token(host, port, user, "a-refresh-token").unwrap();
        assert_eq!(load_password(host, port, user).unwrap(), None);
        assert_eq!(
            load_token(host, port, user).unwrap().as_deref(),
            Some("a-refresh-token")
        );

        delete_token(host, port, user).unwrap();
        assert_eq!(load_token(host, port, user).unwrap(), None);
    }
}
