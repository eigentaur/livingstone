//! Passwords in the macOS Keychain.

use livingstone_core::{ConnectionId, DbError, ErrorKind, Password, Result, SecretStore};

/// The macOS login keychain. Service "livingstone", account = connection id. Blocking:
/// call from background tasks (core already does for `PasswordSource::Stored`).
pub struct Keychain;

const SERVICE: &str = "livingstone";

impl Keychain {
    fn entry(id: ConnectionId) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, &id.0.to_string()).map_err(secret_err)
    }

    /// Whether a password is saved for this connection. Looks at the item's
    /// attributes only, never its secret, so macOS doesn't ask for access.
    pub fn has(id: ConnectionId) -> bool {
        use security_framework::item::{ItemClass, ItemSearchOptions};
        ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(SERVICE)
            .account(&id.0.to_string())
            .load_attributes(true)
            .search()
            .is_ok_and(|found| !found.is_empty())
    }
}

fn secret_err(e: keyring::Error) -> DbError {
    DbError::new(ErrorKind::Secret, e.to_string())
}

impl SecretStore for Keychain {
    fn get(&self, id: ConnectionId) -> Result<Option<Password>> {
        match Self::entry(id)?.get_password() {
            Ok(p) => Ok(Some(Password::new(p))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(secret_err(e)),
        }
    }

    fn set(&self, id: ConnectionId, password: &Password) -> Result<()> {
        Self::entry(id)?.set_password(password.expose()).map_err(secret_err)
    }

    fn delete(&self, id: ConnectionId) -> Result<()> {
        match Self::entry(id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(secret_err(e)),
        }
    }
}
