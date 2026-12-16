//! Secrets live only in the OS credential store: macOS Keychain, Windows
//! Credential Manager or the Secret Service on Linux.
//!
//! If the store is unavailable we return an error; there is deliberately no
//! plaintext fallback. The password itself is never stored and the recovery
//! key is never stored either.

use anyhow::{Context as _, Result, anyhow};
use keyring::Entry;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

const SERVICE: &str = "org.muse.matrix-client";
const SESSION_USER: &str = "session";

/// What we need to restore a login. Kept in the credential store as JSON.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct StoredSession {
    pub homeserver: String,
    pub user_id: String,
    pub device_id: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Name of the encrypted local store directory (not secret).
    pub store_id: String,
}

impl std::fmt::Debug for StoredSession {
    // Never print tokens, even in debug output.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredSession")
            .field("homeserver", &self.homeserver)
            .field("user_id", &self.user_id)
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

fn entry(user: &str) -> Result<Entry> {
    Entry::new(SERVICE, user).map_err(|err| store_error(err, "open"))
}

fn store_error(err: keyring::Error, what: &str) -> anyhow::Error {
    match err {
        keyring::Error::NoStorageAccess(_) | keyring::Error::NoDefaultStore => anyhow!(
            "OSの資格情報ストア（Keychain / Credential Manager / Secret Service）が使えません。\
             セキュリティ上の理由で平文保存は行いません。({what})"
        ),
        other => anyhow!("資格情報ストアのエラー ({what}): {other}"),
    }
}

/// Fails early when the credential store cannot be used at all.
pub fn check_available() -> Result<()> {
    if let Err(err) = Entry::store_status() {
        return Err(anyhow!(
            "OSの資格情報ストアが使えないためログインできません: {err}"
        ));
    }
    Ok(())
}

pub fn save_session(session: &StoredSession) -> Result<()> {
    let json = zeroize::Zeroizing::new(serde_json::to_string(session)?);
    entry(SESSION_USER)?
        .set_password(&json)
        .map_err(|err| store_error(err, "save session"))
}

pub fn load_session() -> Result<Option<StoredSession>> {
    match entry(SESSION_USER)?.get_password() {
        Ok(json) => {
            let json = zeroize::Zeroizing::new(json);
            let session = serde_json::from_str(&json).context("stored session is corrupt")?;
            Ok(Some(session))
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(store_error(err, "load session")),
    }
}

pub fn delete_session() -> Result<()> {
    match entry(SESSION_USER)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(store_error(err, "delete session")),
    }
}

fn passphrase_user(user_id: &str) -> String {
    format!("store-passphrase:{user_id}")
}

/// Passphrase for the encrypted local store (SQLite + crypto store).
/// Generated once per account with a CSPRNG and only ever kept in the OS store.
pub fn store_passphrase(user_id: &str, create: bool) -> Result<zeroize::Zeroizing<String>> {
    let entry = entry(&passphrase_user(user_id))?;
    match entry.get_password() {
        Ok(p) => Ok(zeroize::Zeroizing::new(p)),
        Err(keyring::Error::NoEntry) if create => {
            use base64::Engine as _;
            use rand::RngCore as _;
            let mut bytes = [0u8; 32];
            rand::rng().fill_bytes(&mut bytes);
            let passphrase =
                zeroize::Zeroizing::new(base64::engine::general_purpose::STANDARD_NO_PAD.encode(bytes));
            bytes.zeroize();
            entry
                .set_password(&passphrase)
                .map_err(|err| store_error(err, "save store passphrase"))?;
            Ok(passphrase)
        }
        Err(keyring::Error::NoEntry) => Err(anyhow!("local store passphrase is missing")),
        Err(err) => Err(store_error(err, "load store passphrase")),
    }
}

pub fn delete_store_passphrase(user_id: &str) -> Result<()> {
    match entry(&passphrase_user(user_id))?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(store_error(err, "delete store passphrase")),
    }
}
