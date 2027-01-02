//! Owner-only encrypted file-backed [`super::SecureStorage`] for macOS builds
//! without a stable code-signing identity.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::PathBuf;

use anyhow::anyhow;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom as _, SystemRandom};
use sha2::{Digest as _, Sha256};

use super::Error;

const FORMAT_VERSION: u8 = 1;
const MASTER_KEY_FILE: &str = ".master-key";
const MASTER_KEY_LEN: usize = 32;
const DIR_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;

/// Encrypted file-backed secret store scoped to a directory and service name.
///
/// Ad-hoc signed macOS builds get a fresh `cdhash` on every rebuild, causing the legacy macOS
/// login keychain (`SecKeychain`) to re-prompt for the user's password on launch. Storing
/// AES-256-GCM encrypted files under an owner-only (`0700`/`0600`) directory keeps secrets
/// persistent across rebuilds without triggering Keychain ACL prompts.
pub struct FileSecureStorage {
    service_name: String,
    storage_dir: PathBuf,
    rng: SystemRandom,
}

impl FileSecureStorage {
    pub fn new(service_name: &str, storage_dir: PathBuf) -> Self {
        Self {
            service_name: service_name.to_owned(),
            storage_dir,
            rng: SystemRandom::new(),
        }
    }

    fn entry_path(&self, key: &str) -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(self.service_name.as_bytes());
        hasher.update(b"\0");
        hasher.update(key.as_bytes());
        let digest = hasher.finalize();
        self.storage_dir
            .join(format!("{}.enc", hex_encode(&digest)))
    }

    fn master_key_path(&self) -> PathBuf {
        self.storage_dir.join(MASTER_KEY_FILE)
    }

    fn aad_bytes(&self, key: &str) -> Vec<u8> {
        let mut aad = Vec::with_capacity(self.service_name.len() + 1 + key.len());
        aad.extend_from_slice(self.service_name.as_bytes());
        aad.push(0);
        aad.extend_from_slice(key.as_bytes());
        aad
    }

    fn ensure_storage_dir(&self) -> Result<(), Error> {
        fs::create_dir_all(&self.storage_dir).map_err(|err| Error::Unknown(err.into()))?;
        fs::set_permissions(&self.storage_dir, Permissions::from_mode(DIR_MODE))
            .map_err(|err| Error::Unknown(err.into()))?;
        Ok(())
    }

    fn write_owner_only_temp(&self, prefix: &str, contents: &[u8]) -> Result<PathBuf, Error> {
        let mut suffix_bytes = [0u8; 16];
        self.rng
            .fill(&mut suffix_bytes)
            .map_err(|_| Error::Unknown(anyhow!("failed to generate temp filename entropy")))?;
        let tmp_path = self
            .storage_dir
            .join(format!(".{prefix}-{}.tmp", hex_encode(&suffix_bytes)));

        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(FILE_MODE)
            .open(&tmp_path)
            .map_err(|err| Error::Unknown(err.into()))?;

        let write_result = (|| -> std::io::Result<()> {
            file.set_permissions(Permissions::from_mode(FILE_MODE))?;
            file.write_all(contents)?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(Error::Unknown(err.into()));
        }

        Ok(tmp_path)
    }

    fn key_from_bytes(bytes: &[u8]) -> Result<LessSafeKey, Error> {
        if bytes.len() != MASTER_KEY_LEN {
            return Err(Error::Unknown(anyhow!(
                "invalid secure storage master key length: {}",
                bytes.len()
            )));
        }
        let unbound = UnboundKey::new(&AES_256_GCM, bytes)
            .map_err(|_| Error::Unknown(anyhow!("failed to initialize master key")))?;
        Ok(LessSafeKey::new(unbound))
    }

    fn load_master_key(&self, create_if_missing: bool) -> Result<LessSafeKey, Error> {
        let key_path = self.master_key_path();
        match fs::read(&key_path) {
            Ok(bytes) => Self::key_from_bytes(&bytes),
            Err(err) if err.kind() == ErrorKind::NotFound && create_if_missing => {
                self.ensure_storage_dir()?;
                let mut raw_key = [0u8; MASTER_KEY_LEN];
                self.rng
                    .fill(&mut raw_key)
                    .map_err(|_| Error::Unknown(anyhow!("failed to generate master key")))?;

                // Publish via hard_link so concurrent startups never observe a partial keyfile or
                // clobber an already-published master key.
                let tmp_path = self.write_owner_only_temp("master-key", &raw_key)?;
                let link_result = fs::hard_link(&tmp_path, &key_path);
                let _ = fs::remove_file(&tmp_path);

                match link_result {
                    Ok(()) => Self::key_from_bytes(&raw_key),
                    Err(link_err) if link_err.kind() == ErrorKind::AlreadyExists => {
                        let existing = fs::read(&key_path)
                            .map_err(|read_err| Error::Unknown(read_err.into()))?;
                        Self::key_from_bytes(&existing)
                    }
                    Err(link_err) => Err(Error::Unknown(link_err.into())),
                }
            }
            Err(err) => Err(Error::Unknown(err.into())),
        }
    }
}

impl super::SecureStorage for FileSecureStorage {
    fn write_value(&self, key: &str, value: &str) -> Result<(), Error> {
        self.ensure_storage_dir()?;
        let master_key = self.load_master_key(true)?;

        let mut nonce_bytes = [0u8; NONCE_LEN];
        self.rng
            .fill(&mut nonce_bytes)
            .map_err(|_| Error::Unknown(anyhow!("failed to generate encryption nonce")))?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);

        let mut in_out = value.as_bytes().to_vec();
        master_key
            .seal_in_place_append_tag(nonce, Aad::from(self.aad_bytes(key)), &mut in_out)
            .map_err(|_| Error::Unknown(anyhow!("failed to encrypt secure storage entry")))?;

        let mut payload = Vec::with_capacity(1 + NONCE_LEN + in_out.len());
        payload.push(FORMAT_VERSION);
        payload.extend_from_slice(&nonce_bytes);
        payload.extend_from_slice(&in_out);

        let tmp_path = self.write_owner_only_temp("entry", &payload)?;
        let target_path = self.entry_path(key);
        if let Err(err) = fs::rename(&tmp_path, &target_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(Error::Unknown(err.into()));
        }

        Ok(())
    }

    fn read_value(&self, key: &str) -> Result<String, Error> {
        let target_path = self.entry_path(key);
        let payload = fs::read(&target_path).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                Error::NotFound
            } else {
                Error::Unknown(err.into())
            }
        })?;

        let min_len = 1 + NONCE_LEN + AES_256_GCM.tag_len();
        if payload.len() < min_len {
            return Err(Error::Unknown(anyhow!(
                "secure storage entry is too short ({} bytes)",
                payload.len()
            )));
        }
        if payload[0] != FORMAT_VERSION {
            return Err(Error::Unknown(anyhow!(
                "unsupported secure storage entry version: {}",
                payload[0]
            )));
        }

        let master_key = self.load_master_key(false)?;
        let nonce = Nonce::try_assume_unique_for_key(&payload[1..1 + NONCE_LEN])
            .map_err(|_| Error::Unknown(anyhow!("invalid encryption nonce")))?;

        let mut ciphertext = payload[1 + NONCE_LEN..].to_vec();
        let plaintext_len = master_key
            .open_in_place(nonce, Aad::from(self.aad_bytes(key)), &mut ciphertext)
            .map_err(|_| Error::Unknown(anyhow!("failed to decrypt secure storage entry")))?
            .len();
        ciphertext.truncate(plaintext_len);

        String::from_utf8(ciphertext).map_err(|err| Error::DecodeError(err.utf8_error()))
    }

    fn remove_value(&self, key: &str) -> Result<(), Error> {
        let target_path = self.entry_path(key);
        fs::remove_file(&target_path).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                Error::NotFound
            } else {
                Error::Unknown(err.into())
            }
        })
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
#[path = "file_store_tests.rs"]
mod tests;
