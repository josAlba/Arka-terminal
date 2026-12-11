//! Encrypted profile snapshots for file-based sync (ARK-407).
//!
//! Sync never talks to a server: the user points Arka at a file inside a
//! folder they already sync (Nextcloud, Dropbox, a USB stick, …). The snapshot
//! is a versioned JSON envelope encrypted with a passphrase:
//!
//! ```json
//! { "version": 1, "kdf": "argon2id", "salt": "…", "nonce": "…", "ciphertext": "…" }
//! ```
//!
//! Argon2id derives the key (19 MiB, 2 iterations, 1 lane) and
//! XChaCha20-Poly1305 authenticates the payload, so a wrong passphrase or a
//! tampered file fails with a Spanish error and never yields partial JSON.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use chacha20poly1305::aead::rand_core::{OsRng, RngCore};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

/// Current envelope version.
pub const PROFILE_SYNC_VERSION: u32 = 1;
/// KDF label written into the envelope.
pub const PROFILE_SYNC_KDF: &str = "argon2id";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;
const MEMORY_KIB: u32 = 19_456;
const ITERATIONS: u32 = 2;
const LANES: u32 = 1;

/// Errors that can happen while sealing or opening a sync snapshot.
#[derive(Debug, Error)]
pub enum ProfileSyncError {
    #[error("la passphrase no puede estar vacía")]
    EmptyPassphrase,
    #[error("no se pudo derivar la clave del perfil: {0}")]
    Kdf(String),
    #[error("no se pudo cifrar el perfil: {0}")]
    Encrypt(String),
    #[error("no se pudo descifrar el perfil: passphrase incorrecta o archivo dañado")]
    Decrypt,
    #[error("el archivo de sincronización no es válido: {0}")]
    Invalid(String),
    #[error("versión de sincronización no soportada: {0}")]
    UnsupportedVersion(u32),
}

#[derive(Debug, Serialize, Deserialize)]
struct Envelope {
    version: u32,
    kdf: String,
    salt: String,
    nonce: String,
    ciphertext: String,
}

/// Encrypts a profile snapshot and returns the JSON envelope.
pub fn encrypt_profile_sync(
    plaintext: &[u8],
    passphrase: &str,
) -> Result<String, ProfileSyncError> {
    let passphrase = Zeroizing::new(passphrase.trim().to_owned());
    if passphrase.is_empty() {
        return Err(ProfileSyncError::EmptyPassphrase);
    }
    let mut salt = [0u8; SALT_LEN];
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce);
    let key = derive_key(&passphrase, &salt)?;
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&nonce), plaintext)
        .map_err(|error| ProfileSyncError::Encrypt(error.to_string()))?;
    let envelope = Envelope {
        version: PROFILE_SYNC_VERSION,
        kdf: PROFILE_SYNC_KDF.to_owned(),
        salt: BASE64.encode(salt),
        nonce: BASE64.encode(nonce),
        ciphertext: BASE64.encode(ciphertext),
    };
    serde_json::to_string_pretty(&envelope)
        .map_err(|error| ProfileSyncError::Invalid(error.to_string()))
}

/// Decrypts a JSON envelope produced by [`encrypt_profile_sync`].
pub fn decrypt_profile_sync(envelope: &str, passphrase: &str) -> Result<Vec<u8>, ProfileSyncError> {
    let passphrase = Zeroizing::new(passphrase.trim().to_owned());
    if passphrase.is_empty() {
        return Err(ProfileSyncError::EmptyPassphrase);
    }
    let envelope: Envelope = serde_json::from_str(envelope)
        .map_err(|error| ProfileSyncError::Invalid(error.to_string()))?;
    if envelope.version != PROFILE_SYNC_VERSION {
        return Err(ProfileSyncError::UnsupportedVersion(envelope.version));
    }
    if envelope.kdf != PROFILE_SYNC_KDF {
        return Err(ProfileSyncError::Invalid(format!("KDF desconocido {}", envelope.kdf)));
    }
    let salt = BASE64
        .decode(envelope.salt)
        .map_err(|error| ProfileSyncError::Invalid(error.to_string()))?;
    let nonce = BASE64
        .decode(envelope.nonce)
        .map_err(|error| ProfileSyncError::Invalid(error.to_string()))?;
    let ciphertext = BASE64
        .decode(envelope.ciphertext)
        .map_err(|error| ProfileSyncError::Invalid(error.to_string()))?;
    if salt.len() != SALT_LEN || nonce.len() != NONCE_LEN {
        return Err(ProfileSyncError::Invalid("salt o nonce con longitud inesperada".to_owned()));
    }
    let key = derive_key(&passphrase, &salt)?;
    let cipher = XChaCha20Poly1305::new((&*key).into());
    cipher
        .decrypt(XNonce::from_slice(&nonce), ciphertext.as_slice())
        .map_err(|_| ProfileSyncError::Decrypt)
}

fn derive_key(passphrase: &str, salt: &[u8]) -> Result<Zeroizing<[u8; KEY_LEN]>, ProfileSyncError> {
    let params = Params::new(MEMORY_KIB, ITERATIONS, LANES, Some(KEY_LEN))
        .map_err(|error| ProfileSyncError::Kdf(error.to_string()))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    argon
        .hash_password_into(passphrase.as_bytes(), salt, &mut *key)
        .map_err(|error| ProfileSyncError::Kdf(error.to_string()))?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &[u8] = br#"{"name":"Ana","email":"ana@example.com"}"#;

    #[test]
    fn roundtrip_returns_the_original_bytes() {
        let envelope = encrypt_profile_sync(DOC, "frase secreta").unwrap();
        let plain = decrypt_profile_sync(&envelope, "frase secreta").unwrap();
        assert_eq!(plain, DOC);
    }

    #[test]
    fn wrong_passphrase_and_tampering_fail_closed() {
        let envelope = encrypt_profile_sync(DOC, "frase secreta").unwrap();
        assert!(matches!(
            decrypt_profile_sync(&envelope, "otra frase"),
            Err(ProfileSyncError::Decrypt)
        ));

        let mut value: serde_json::Value = serde_json::from_str(&envelope).unwrap();
        value["ciphertext"] = serde_json::Value::String(BASE64.encode(b"tampered"));
        let tampered = serde_json::to_string(&value).unwrap();
        assert!(decrypt_profile_sync(&tampered, "frase secreta").is_err());
    }

    #[test]
    fn empty_passphrase_and_invalid_json_are_rejected() {
        assert!(matches!(encrypt_profile_sync(DOC, "   "), Err(ProfileSyncError::EmptyPassphrase)));
        assert!(matches!(
            decrypt_profile_sync("no es json", "x"),
            Err(ProfileSyncError::Invalid(_))
        ));
    }

    #[test]
    fn the_envelope_never_contains_the_plaintext() {
        let envelope = encrypt_profile_sync(DOC, "frase secreta").unwrap();
        assert!(!envelope.contains("ana@example.com"));
        assert!(envelope.contains("\"version\": 1"));
        assert!(envelope.contains(PROFILE_SYNC_KDF));
    }
}
