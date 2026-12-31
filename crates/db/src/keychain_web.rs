//! The browser build has nowhere to keep passwords (and no Postgres to need them).

use livingstone_core::{ConnectionId, Password, Result, SecretStore};

pub struct Keychain;

impl Keychain {
    pub fn has(_: ConnectionId) -> bool {
        false
    }
}

impl SecretStore for Keychain {
    fn get(&self, _: ConnectionId) -> Result<Option<Password>> {
        Ok(None)
    }

    fn set(&self, _: ConnectionId, _: &Password) -> Result<()> {
        Ok(())
    }

    fn delete(&self, _: ConnectionId) -> Result<()> {
        Ok(())
    }
}
