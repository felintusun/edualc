//! The Anthropic API key in the desktop's keyring: the Secret Service on Linux, the Credential
//! Manager on Windows. Only the daemon reaches it.

use crate::ipc::ApiKey;

/// What the keyring shows the key as.
#[cfg(unix)]
const LABEL: &str = "edualc: Anthropic API key";
/// How edualc finds its key among the keyring's items.
#[cfg(unix)]
const ATTRIBUTES: [(&str, &str); 2] = [("application", "edualc"), ("secret", "anthropic-api-key")];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[cfg(unix)]
    #[error("couldn't reach the keyring: {0}")]
    Keyring(#[from] oo7::Error),
    #[cfg(windows)]
    #[error("couldn't reach the Credential Manager: {0}")]
    Keyring(#[from] keyring::Error),
    #[cfg(unix)]
    #[error("the API key in the keyring isn't text: {0}")]
    NotText(#[source] std::str::Utf8Error),
    #[error("the API key in the keyring isn't one")]
    NotAKey,
}

/// Opens the keyring unlocked; the desktop asks for its password if it is locked.
#[cfg(unix)]
async fn unlocked() -> Result<oo7::Keyring, Error> {
    let keyring = oo7::Keyring::new().await?;
    keyring.unlock().await?;
    Ok(keyring)
}

/// Keeps `key`, in place of one kept before.
#[cfg(unix)]
pub(crate) async fn store(key: &ApiKey) -> Result<(), Error> {
    unlocked()
        .await?
        .create_item(LABEL, &ATTRIBUTES, oo7::Secret::text(key.as_str()), true)
        .await?;
    Ok(())
}

#[cfg(unix)]
pub(crate) async fn remove() -> Result<(), Error> {
    unlocked().await?.delete(&ATTRIBUTES).await?;
    Ok(())
}

/// Returns whether a key is kept, without unlocking the keyring.
#[cfg(unix)]
pub(crate) async fn stored() -> Result<bool, Error> {
    let keyring = oo7::Keyring::new().await?;
    Ok(!keyring.search_items(&ATTRIBUTES).await?.is_empty())
}

/// Returns the key kept, if one is.
#[cfg(unix)]
pub(crate) async fn load() -> Result<Option<ApiKey>, Error> {
    let keyring = unlocked().await?;
    let Some(item) = keyring.search_items(&ATTRIBUTES).await?.into_iter().next() else {
        return Ok(None);
    };
    item.unlock().await?;
    let secret = item.secret().await?;
    let text = std::str::from_utf8(secret.as_bytes()).map_err(Error::NotText)?;
    ApiKey::parse(text).map(Some).ok_or(Error::NotAKey)
}

/// The Credential Manager's name for the key: a generic credential, `<user>.<service>`.
#[cfg(windows)]
const SERVICE: &str = "edualc";
#[cfg(windows)]
const USER: &str = "anthropic-api-key";

/// The key's entry; the Credential Manager answers at once, without asking you anything.
#[cfg(windows)]
fn entry() -> Result<keyring::Entry, Error> {
    Ok(keyring::Entry::new(SERVICE, USER)?)
}

/// Keeps `key`, in place of one kept before.
#[cfg(windows)]
pub(crate) async fn store(key: &ApiKey) -> Result<(), Error> {
    Ok(entry()?.set_password(key.as_str())?)
}

#[cfg(windows)]
pub(crate) async fn remove() -> Result<(), Error> {
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Returns whether a key is kept.
#[cfg(windows)]
pub(crate) async fn stored() -> Result<bool, Error> {
    Ok(load().await?.is_some())
}

/// Returns the key kept, if one is.
#[cfg(windows)]
pub(crate) async fn load() -> Result<Option<ApiKey>, Error> {
    match entry()?.get_password() {
        Ok(text) => ApiKey::parse(&text).map(Some).ok_or(Error::NotAKey),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
