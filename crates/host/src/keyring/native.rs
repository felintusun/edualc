//! The Anthropic API key in the OS credential store (Windows Credential Manager, macOS Keychain).

use crate::ipc::ApiKey;

/// The credential store's name for the key.
const SERVICE: &str = "edualc";
const USER: &str = "anthropic-api-key";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("couldn't reach the OS credential store: {0}")]
    Keyring(#[from] keyring::Error),
    #[error("the API key in the keyring isn't one")]
    NotAKey,
}

fn entry() -> Result<keyring::Entry, Error> {
    Ok(keyring::Entry::new(SERVICE, USER)?)
}

/// Keeps `key`, in place of one kept before.
pub(crate) async fn store(key: &ApiKey) -> Result<(), Error> {
    Ok(entry()?.set_password(key.as_str())?)
}

pub(crate) async fn remove() -> Result<(), Error> {
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Returns whether a key is kept.
pub(crate) async fn stored() -> Result<bool, Error> {
    Ok(load().await?.is_some())
}

/// Returns the key kept, if one is.
pub(crate) async fn load() -> Result<Option<ApiKey>, Error> {
    match entry()?.get_password() {
        Ok(text) => ApiKey::parse(&text).map(Some).ok_or(Error::NotAKey),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
