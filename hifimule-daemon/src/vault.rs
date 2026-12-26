use chacha20poly1305::{
    ChaCha20Poly1305, Nonce,
    aead::{Aead, KeyInit},
};
use rand::{TryRng, rngs::SysRng};
use secrecy::{ExposeSecret, SecretBox};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum VaultError {
    #[error("Hardware ID extraction failed: {0}")]
    HardwareId(String),
    #[error("Cryptographic operation failed")]
    Crypto,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Invalid vault payload")]
    InvalidPayload,
}

// This key is bound to the machine identifier. A backup containing both the
// identifier and the vault requires additional OS or backup-level protection.
fn derive_key(app_salt: &str) -> Result<SecretBox<[u8; 32]>, VaultError> {
    let hw_uid = machine_uid::get().map_err(|e| VaultError::HardwareId(e.to_string()))?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(hw_uid.as_bytes());
    hasher.update(app_salt.as_bytes());
    Ok(SecretBox::new(Box::new(*hasher.finalize().as_bytes())))
}

/// Encrypts `plaintext` and writes `[12-byte random nonce][ciphertext+tag]` to `path`.
/// Uses write-to-temp-then-rename to prevent a corrupt vault on interrupted writes.
pub fn encrypt_file(path: &Path, plaintext: &str, app_salt: &str) -> Result<(), VaultError> {
    let key = derive_key(app_salt)?;
    let cipher = ChaCha20Poly1305::new(key.expose_secret().into());

    let mut nonce_bytes = [0u8; 12];
    SysRng
        .try_fill_bytes(&mut nonce_bytes)
        .map_err(|_| VaultError::Crypto)?;
    let nonce = Nonce::from(nonce_bytes);

    let ciphertext = cipher
        .encrypt(&nonce, plaintext.as_bytes())
        .map_err(|_| VaultError::Crypto)?;

    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;

    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(&nonce_bytes)?;
    temporary.write_all(&ciphertext)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Reads `[12-byte nonce][ciphertext+16-byte tag]` from `path` and decrypts it.
pub fn decrypt_file(path: &Path, app_salt: &str) -> Result<String, VaultError> {
    let mut file = fs::File::open(path)?;
    #[cfg(unix)]
    crate::paths::restrict_data_file(&file)?;
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    // Minimum valid size: 12-byte nonce + 16-byte AEAD tag (for empty plaintext)
    if data.len() < 28 {
        return Err(VaultError::InvalidPayload);
    }
    let (nonce_bytes, ciphertext) = data.split_at(12);
    let nonce = <&Nonce>::try_from(nonce_bytes).map_err(|_| VaultError::InvalidPayload)?;

    let key = derive_key(app_salt)?;
    let cipher = ChaCha20Poly1305::new(key.expose_secret().into());

    let plaintext = cipher
        .decrypt(nonce, ciphertext)
        .map_err(|_| VaultError::Crypto)?;

    String::from_utf8(plaintext).map_err(|_| VaultError::InvalidPayload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_roundtrip_uses_fresh_nonces_and_rejects_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.vault");
        encrypt_file(&path, "saved credential", "test-salt").unwrap();
        let first = fs::read(&path).unwrap();
        assert_eq!(decrypt_file(&path, "test-salt").unwrap(), "saved credential");

        encrypt_file(&path, "saved credential", "test-salt").unwrap();
        let mut second = fs::read(&path).unwrap();
        assert_ne!(&first[..12], &second[..12]);
        *second.last_mut().unwrap() ^= 1;
        fs::write(&path, second).unwrap();
        assert!(matches!(decrypt_file(&path, "test-salt"), Err(VaultError::Crypto)));
    }
}
