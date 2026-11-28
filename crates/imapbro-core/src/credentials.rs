//! Account passwords, kept in the operating system's credential store
//! (Windows Credential Manager, macOS Keychain, Secret Service) and nowhere
//! else: never in the archive, never in logs.
//!
//! A password belongs to a mailbox on a server, not to an archive, so two
//! archives of the same mailbox share one stored password.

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
}
