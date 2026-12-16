use std::path::PathBuf;

use directories::ProjectDirs;

fn dirs() -> ProjectDirs {
    ProjectDirs::from("org", "Muse", "Muse").expect("no home directory available")
}

pub fn config_dir() -> PathBuf {
    dirs().config_dir().to_path_buf()
}

/// Root of the encrypted matrix-sdk stores. One sub-directory per account.
pub fn data_dir() -> PathBuf {
    dirs().data_local_dir().to_path_buf()
}

pub fn cache_dir() -> PathBuf {
    dirs().cache_dir().to_path_buf()
}

/// Directory name for one account's store, derived from the user id so it is
/// filesystem-safe.
pub fn account_store_dir(user_id: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(user_id.as_bytes());
    let name: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    data_dir().join("accounts").join(name)
}
