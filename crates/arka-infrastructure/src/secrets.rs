use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use argon2::{Algorithm, Argon2, Params, Version};
use arka_application::{SecretError, SecretStore};
use arka_domain::HostId;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use chacha20poly1305::{
    aead::{rand_core::RngCore, Aead, KeyInit, OsRng},
    XChaCha20Poly1305, XNonce,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// Service name under which Arka stores host passwords in the OS keyring.
const KEYRING_SERVICE: &str = "arka-terminal";

/// Environment variable holding the passphrase directly.
pub(crate) const PASSPHRASE_ENV: &str = "ARKA_SECRETS_PASSPHRASE";

/// Environment variable pointing to a file whose trimmed contents are the
/// passphrase.
pub(crate) const PASSPHRASE_FILE_ENV: &str = "ARKA_SECRETS_PASSPHRASE_FILE";

/// Current envelope version written by Arka.
const ENVELOPE_VERSION: u32 = 1;

/// Name of the key derivation function recorded in the envelope.
const KDF_NAME: &str = "argon2id";

/// Argon2id memory cost, in kibibytes (19 MiB, the OWASP baseline).
const KDF_MEMORY_KIB: u32 = 19 * 1024;

/// Argon2id time cost (iterations).
const KDF_ITERATIONS: u32 = 2;

/// Argon2id parallelism.
const KDF_PARALLELISM: u32 = 1;

/// Derived key length in bytes.
const KEY_LEN: usize = 32;

/// Random per-file salt length in bytes.
const SALT_LEN: usize = 16;

/// XChaCha20-Poly1305 nonce length in bytes.
const NONCE_LEN: usize = 24;

/// Versioned JSON envelope used for encrypted `secrets.json` files.
#[derive(Debug, Serialize, Deserialize)]
struct SecretsEnvelope {
    version: u32,
    kdf: String,
    salt: String,
    nonce: String,
    ciphertext: String,
}

/// Passphrase-backed at-rest encryption for the file secret store.
///
/// The passphrase is kept in a [`Zeroizing`] buffer and never logged or
/// serialized. The debug impl is intentionally omitted so it cannot leak.
pub struct SecretsEncryption {
    passphrase: Zeroizing<String>,
}

impl SecretsEncryption {
    #[must_use]
    pub fn new(passphrase: Zeroizing<String>) -> Self {
        Self { passphrase }
    }

    /// Derive a 32-byte key from the passphrase and a per-file salt.
    fn derive_key(&self, salt: &[u8]) -> Result<[u8; KEY_LEN], SecretError> {
        let params = Params::new(KDF_MEMORY_KIB, KDF_ITERATIONS, KDF_PARALLELISM, Some(KEY_LEN))
            .map_err(|error| {
                SecretError::new(format!("parámetros de Argon2id inválidos: {error}"))
            })?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut key = [0u8; KEY_LEN];
        argon2.hash_password_into(self.passphrase.as_bytes(), salt, &mut key).map_err(|error| {
            SecretError::new(format!("no se pudo derivar la clave de cifrado: {error}"))
        })?;
        Ok(key)
    }

    /// Serialize `plaintext` into a fresh encrypted envelope.
    fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>, SecretError> {
        let mut salt = [0u8; SALT_LEN];
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut salt);
        OsRng.fill_bytes(&mut nonce);
        let key = self.derive_key(&salt)?;
        let cipher = XChaCha20Poly1305::new_from_slice(&key)
            .map_err(|_| SecretError::new("clave de cifrado inválida"))?;
        let ciphertext = cipher
            .encrypt(&XNonce::from(nonce), plaintext)
            .map_err(|_| SecretError::new("no se pudo cifrar el archivo de secretos"))?;
        let envelope = SecretsEnvelope {
            version: ENVELOPE_VERSION,
            kdf: KDF_NAME.to_owned(),
            salt: BASE64.encode(salt),
            nonce: BASE64.encode(nonce),
            ciphertext: BASE64.encode(ciphertext),
        };
        serde_json::to_vec_pretty(&envelope)
            .map_err(|error| SecretError::new(format!("no se pudo serializar el sobre: {error}")))
    }

    /// Decrypt an envelope, returning the plaintext in a zeroizing buffer.
    fn open(&self, envelope: &SecretsEnvelope) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        if envelope.version != ENVELOPE_VERSION {
            return Err(SecretError::new(format!(
                "versión de secrets.json no soportada: {} (se esperaba {ENVELOPE_VERSION}).",
                envelope.version
            )));
        }
        if envelope.kdf != KDF_NAME {
            return Err(SecretError::new(format!(
                "kdf de secrets.json no soportado: '{}' (se esperaba '{KDF_NAME}').",
                envelope.kdf
            )));
        }
        let salt = decode_field(&envelope.salt, "salt")?;
        let nonce = decode_field(&envelope.nonce, "nonce")?;
        let ciphertext = decode_field(&envelope.ciphertext, "ciphertext")?;
        if salt.len() != SALT_LEN || nonce.len() != NONCE_LEN {
            return Err(SecretError::new(
                "formato de secrets.json inválido: salt o nonce con longitud incorrecta.",
            ));
        }
        let key = self.derive_key(&salt)?;
        let cipher = XChaCha20Poly1305::new_from_slice(&key)
            .map_err(|_| SecretError::new("clave de cifrado inválida"))?;
        let nonce: [u8; NONCE_LEN] = nonce
            .as_slice()
            .try_into()
            .map_err(|_| SecretError::new("formato de secrets.json inválido: nonce."))?;
        let plaintext =
            cipher.decrypt(&XNonce::from(nonce), ciphertext.as_ref()).map_err(|_| {
                SecretError::new(
                "no se pudo descifrar secrets.json: la passphrase es incorrecta o el archivo fue \
                 alterado.",
            )
            })?;
        Ok(Zeroizing::new(plaintext))
    }
}

/// Decode a base64 envelope field into bytes, mapping corruption to a Spanish
/// error that never reveals the value.
fn decode_field(raw: &str, field: &str) -> Result<Vec<u8>, SecretError> {
    BASE64
        .decode(raw)
        .map_err(|_| SecretError::new(format!("formato de secrets.json inválido: {field}.")))
}

/// JSON file secret store, created with `0600` permissions on Unix.
///
/// Still used directly for existing installations and as the fallback of
/// [`FallbackSecretStore`] when the OS keyring is unavailable.
pub struct FileSecretStore {
    path: PathBuf,
    cache: Mutex<HashMap<HostId, Zeroizing<String>>>,
    encryption: Option<SecretsEncryption>,
}

impl FileSecretStore {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, SecretError> {
        Self::open_with_encryption(path, None)
    }

    /// Open the store, optionally encrypting every future write.
    ///
    /// A legacy plaintext map still loads when encryption is enabled; the next
    /// save migrates it to the versioned envelope.
    pub fn open_with_encryption(
        path: impl Into<PathBuf>,
        encryption: Option<SecretsEncryption>,
    ) -> Result<Self, SecretError> {
        let path = path.into();
        let cache = load(&path, encryption.as_ref())?;
        Ok(Self { path, cache: Mutex::new(cache), encryption })
    }

    fn persist(&self, cache: &HashMap<HostId, Zeroizing<String>>) -> Result<(), SecretError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| SecretError::new(error.to_string()))?;
        }
        // Borrow passwords from the zeroizing cache so no extra plaintext copy
        // survives serialization.
        let serialized: HashMap<String, &str> =
            cache.iter().map(|(id, password)| (id.to_string(), password.as_str())).collect();
        let plaintext = Zeroizing::new(
            serde_json::to_vec_pretty(&serialized)
                .map_err(|error| SecretError::new(error.to_string()))?,
        );
        let contents = match &self.encryption {
            Some(encryption) => encryption.seal(&plaintext)?,
            None => plaintext.to_vec(),
        };

        let temporary = self.path.with_extension("json.tmp");
        write_private(&temporary, &contents)?;
        std::fs::rename(&temporary, &self.path)
            .map_err(|error| SecretError::new(error.to_string()))?;
        set_private(&self.path)?;
        Ok(())
    }
}

impl SecretStore for FileSecretStore {
    fn set_password(&self, host: HostId, password: &str) -> Result<(), SecretError> {
        let mut cache =
            self.cache.lock().map_err(|_| SecretError::new("almacén de secretos bloqueado"))?;
        cache.insert(host, Zeroizing::new(password.to_owned()));
        self.persist(&cache)
    }

    fn get_password(&self, host: HostId) -> Result<Option<String>, SecretError> {
        let cache =
            self.cache.lock().map_err(|_| SecretError::new("almacén de secretos bloqueado"))?;
        Ok(cache.get(&host).map(|password| password.to_string()))
    }

    fn delete_password(&self, host: HostId) -> Result<(), SecretError> {
        let mut cache =
            self.cache.lock().map_err(|_| SecretError::new("almacén de secretos bloqueado"))?;
        cache.remove(&host);
        self.persist(&cache)
    }
}

/// Resolve the passphrase from an explicit value or a file, in that order.
///
/// Returns `None` when neither source is configured. An unreadable or empty
/// passphrase file is an error: silently ignoring it would let the store run
/// without the key the user asked for.
pub(crate) fn resolve_passphrase(
    direct: Option<&str>,
    file: Option<&Path>,
) -> Result<Option<Zeroizing<String>>, SecretError> {
    if let Some(value) = direct.map(str::trim).filter(|value| !value.is_empty()) {
        return Ok(Some(Zeroizing::new(value.to_owned())));
    }
    let Some(file) = file else {
        return Ok(None);
    };
    let raw = std::fs::read_to_string(file).map_err(|error| {
        SecretError::new(format!(
            "no se pudo leer el archivo de passphrase {}: {error}",
            file.display()
        ))
    })?;
    let value = raw.trim();
    if value.is_empty() {
        return Err(SecretError::new(format!(
            "el archivo de passphrase {} está vacío.",
            file.display()
        )));
    }
    Ok(Some(Zeroizing::new(value.to_owned())))
}

/// Build the encryption layer for the resolved configuration.
///
/// Failing fast is deliberate: if encryption is enabled but the passphrase is
/// missing, writing plaintext would silently violate the user's choice.
pub(crate) fn encryption_from_sources(
    enabled: bool,
    direct: Option<&str>,
    file: Option<&Path>,
) -> Result<Option<SecretsEncryption>, SecretError> {
    if !enabled {
        return Ok(None);
    }
    match resolve_passphrase(direct, file)? {
        Some(passphrase) => Ok(Some(SecretsEncryption::new(passphrase))),
        None => Err(SecretError::new(
            "el cifrado de secrets.json está activado (secrets_encryption = \"passphrase\") pero no \
             se encontró la passphrase: define ARKA_SECRETS_PASSPHRASE o \
             ARKA_SECRETS_PASSPHRASE_FILE.",
        )),
    }
}

/// Minimal OS keyring facade so the secret store can be tested without DBus.
trait KeyringBackend: Send + Sync {
    fn set(&self, service: &str, user: &str, password: &str) -> Result<(), String>;
    fn get(&self, service: &str, user: &str) -> Result<Option<String>, String>;
    fn delete(&self, service: &str, user: &str) -> Result<(), String>;

    /// Health probe used once at startup.
    ///
    /// The default only reads a sentinel entry: any answer (including
    /// `Ok(None)` when it does not exist) proves the backend is reachable.
    fn probe(&self) -> Result<(), String> {
        self.get(KEYRING_SERVICE, "__arka_healthcheck__").map(|_| ())
    }
}

/// OS keyring backend built on the `keyring` crate (Secret Service, Keychain,
/// Credential Manager).
struct SystemKeyring;

impl KeyringBackend for SystemKeyring {
    fn set(&self, service: &str, user: &str, password: &str) -> Result<(), String> {
        keyring::v1::Entry::new(service, user)
            .map_err(|error| error.to_string())?
            .set_password(password)
            .map_err(|error| error.to_string())
    }

    fn get(&self, service: &str, user: &str) -> Result<Option<String>, String> {
        let entry = match keyring::v1::Entry::new(service, user) {
            Ok(entry) => entry,
            Err(keyring::v1::Error::NoEntry) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        match entry.get_password() {
            Ok(password) => Ok(Some(password)),
            Err(keyring::v1::Error::NoEntry) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    fn delete(&self, service: &str, user: &str) -> Result<(), String> {
        let entry = match keyring::v1::Entry::new(service, user) {
            Ok(entry) => entry,
            Err(keyring::v1::Error::NoEntry) => return Ok(()),
            Err(error) => return Err(error.to_string()),
        };
        match entry.delete_credential() {
            Ok(()) | Err(keyring::v1::Error::NoEntry) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
}

/// `SecretStore` adapter over a [`KeyringBackend`].
///
/// It stays private: the public wiring exposes [`FallbackSecretStore`] instead,
/// so the generic parameter never leaks into the bootstrap API.
struct KeyringSecretStore<B: KeyringBackend> {
    backend: B,
}

impl<B: KeyringBackend> KeyringSecretStore<B> {
    fn new(backend: B) -> Self {
        Self { backend }
    }

    fn probe(&self) -> bool {
        self.backend.probe().is_ok()
    }
}

impl<B: KeyringBackend> SecretStore for KeyringSecretStore<B> {
    fn set_password(&self, host: HostId, password: &str) -> Result<(), SecretError> {
        let user = host.to_string();
        self.backend.set(KEYRING_SERVICE, &user, password).map_err(SecretError::new)
    }

    fn get_password(&self, host: HostId) -> Result<Option<String>, SecretError> {
        let user = host.to_string();
        self.backend.get(KEYRING_SERVICE, &user).map_err(SecretError::new)
    }

    fn delete_password(&self, host: HostId) -> Result<(), SecretError> {
        let user = host.to_string();
        self.backend.delete(KEYRING_SERVICE, &user).map_err(SecretError::new)
    }
}

/// Store that prefers the OS keyring and falls back to the `0600` file.
///
/// Existing installations that still keep passwords in `secrets.json` keep
/// working: reads fall back to the file whenever the keyring has no entry or
/// cannot be reached.
pub struct FallbackSecretStore {
    keyring: Arc<dyn SecretStore>,
    file: FileSecretStore,
    keyring_probe: Option<KeyringProbe>,
}

/// Optional health probe injected by [`fallback_store`]. Kept as a closure so
/// the generic [`KeyringSecretStore`] never leaks into the public API.
type KeyringProbe = Arc<dyn Fn() -> bool + Send + Sync>;

impl FallbackSecretStore {
    #[must_use]
    pub fn new(keyring: Arc<dyn SecretStore>, file: FileSecretStore) -> Self {
        Self { keyring, file, keyring_probe: None }
    }

    /// Report whether the OS keyring looked reachable at startup.
    ///
    /// `None` means the store was built without a probe (tests or callers that
    /// injected their own keyring), so health is unknown. The probe is called
    /// at most once per invocation and may block on DBus; callers should run it
    /// once during bootstrap.
    #[must_use]
    pub fn keyring_available(&self) -> Option<bool> {
        self.keyring_probe.as_ref().map(|probe| probe())
    }
}

impl SecretStore for FallbackSecretStore {
    fn set_password(&self, host: HostId, password: &str) -> Result<(), SecretError> {
        match self.keyring.set_password(host, password) {
            Ok(()) => Ok(()),
            Err(_) => {
                // Drop any stale keyring value so it cannot shadow the file.
                let _ = self.keyring.delete_password(host);
                self.file.set_password(host, password)
            }
        }
    }

    fn get_password(&self, host: HostId) -> Result<Option<String>, SecretError> {
        match self.keyring.get_password(host) {
            Ok(Some(password)) => Ok(Some(password)),
            Ok(None) | Err(_) => self.file.get_password(host),
        }
    }

    fn delete_password(&self, host: HostId) -> Result<(), SecretError> {
        // A keyring failure must not block cleaning the file fallback.
        let _ = self.keyring.delete_password(host);
        self.file.delete_password(host)
    }
}

/// Build the production store: OS keyring first, `0600` file as fallback.
///
/// Constructing the store does not touch the keyring, so bootstrap cannot fail
/// because Secret Service/DBus is unavailable. The injected probe is only run
/// when the caller asks for [`FallbackSecretStore::keyring_available`], which
/// bootstrap does once to decide whether to warn about plaintext fallback.
pub(crate) fn fallback_store(
    path: impl Into<PathBuf>,
    encryption: Option<SecretsEncryption>,
) -> Result<FallbackSecretStore, SecretError> {
    let file = FileSecretStore::open_with_encryption(path, encryption)?;
    let keyring = Arc::new(KeyringSecretStore::new(SystemKeyring));
    let probe_source = Arc::clone(&keyring);
    let keyring_probe: KeyringProbe = Arc::new(move || probe_source.probe());
    let keyring: Arc<dyn SecretStore> = keyring;
    Ok(FallbackSecretStore { keyring, file, keyring_probe: Some(keyring_probe) })
}

fn load(
    path: &Path,
    encryption: Option<&SecretsEncryption>,
) -> Result<HashMap<HostId, Zeroizing<String>>, SecretError> {
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let raw = std::fs::read_to_string(path).map_err(|error| SecretError::new(error.to_string()))?;
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    let value: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|error| SecretError::new(format!("secrets.json no es JSON válido: {error}")))?;
    let parsed: HashMap<String, String> = if is_envelope(&value) {
        let envelope: SecretsEnvelope = serde_json::from_value(value)
            .map_err(|error| SecretError::new(format!("sobre de secretos inválido: {error}")))?;
        let Some(encryption) = encryption else {
            return Err(SecretError::new(
                "secrets.json está cifrado pero secrets_encryption no está activado; configura \
                 secrets_encryption = \"passphrase\" y la passphrase para poder leerlo.",
            ));
        };
        let plaintext = encryption.open(&envelope)?;
        serde_json::from_slice(&plaintext)
            .map_err(|error| SecretError::new(format!("secretos descifrados inválidos: {error}")))?
    } else {
        // Legacy plaintext map: still loads, and the next save migrates it.
        serde_json::from_value(value)
            .map_err(|error| SecretError::new(format!("secrets.json inválido: {error}")))?
    };
    let mut cache = HashMap::with_capacity(parsed.len());
    for (id, password) in parsed {
        let id = id.parse::<HostId>().map_err(|error| SecretError::new(error.to_string()))?;
        cache.insert(id, Zeroizing::new(password));
    }
    Ok(cache)
}

/// An envelope is any JSON object carrying a `ciphertext` field. Legacy maps
/// only contain host UUID keys, so they can never be mistaken for one.
fn is_envelope(value: &serde_json::Value) -> bool {
    value.get("ciphertext").is_some()
}

fn write_private(path: &Path, contents: &[u8]) -> Result<(), SecretError> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| SecretError::new(error.to_string()))?;
    file.write_all(contents).map_err(|error| SecretError::new(error.to_string()))?;
    file.flush().map_err(|error| SecretError::new(error.to_string()))?;
    Ok(())
}

fn set_private(path: &Path) -> Result<(), SecretError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| SecretError::new(error.to_string()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("arka-secrets-{name}-{}.json", std::process::id()))
    }

    #[test]
    fn stores_loads_and_deletes_secrets() {
        let path = temp_path("roundtrip");
        let _ = std::fs::remove_file(&path);
        let host = HostId::new();

        {
            let store = FileSecretStore::open(&path).unwrap();
            store.set_password(host, "s3cret").unwrap();
            assert_eq!(store.get_password(host).unwrap().as_deref(), Some("s3cret"));
        }

        let reopened = FileSecretStore::open(&path).unwrap();
        assert_eq!(reopened.get_password(host).unwrap().as_deref(), Some("s3cret"));
        reopened.delete_password(host).unwrap();
        assert!(reopened.get_password(host).unwrap().is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let path = temp_path("perms");
        let _ = std::fs::remove_file(&path);
        let store = FileSecretStore::open(&path).unwrap();
        store.set_password(HostId::new(), "x").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_file(&path);
    }

    fn encryption() -> SecretsEncryption {
        SecretsEncryption::new(Zeroizing::new("correct horse battery staple".to_owned()))
    }

    fn open_encrypted(path: &Path) -> Result<FileSecretStore, SecretError> {
        FileSecretStore::open_with_encryption(path, Some(encryption()))
    }

    #[test]
    fn encrypted_store_roundtrips() {
        let path = temp_path("encrypted-roundtrip");
        let _ = std::fs::remove_file(&path);
        let host = HostId::new();

        {
            let store = open_encrypted(&path).unwrap();
            store.set_password(host, "s3cret").unwrap();
            assert_eq!(store.get_password(host).unwrap().as_deref(), Some("s3cret"));
        }

        let reopened = open_encrypted(&path).unwrap();
        assert_eq!(reopened.get_password(host).unwrap().as_deref(), Some("s3cret"));
        reopened.delete_password(host).unwrap();
        let again = open_encrypted(&path).unwrap();
        assert!(again.get_password(host).unwrap().is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn legacy_plaintext_migrates_to_the_envelope_on_save() {
        let path = temp_path("encrypted-migrate");
        let _ = std::fs::remove_file(&path);
        let legacy_host = HostId::new();
        let new_host = HostId::new();

        let plain = FileSecretStore::open(&path).unwrap();
        plain.set_password(legacy_host, "legacy").unwrap();
        let legacy_raw = std::fs::read_to_string(&path).unwrap();
        assert!(!legacy_raw.contains("ciphertext"), "el formato antiguo es un mapa plano");

        let store = open_encrypted(&path).unwrap();
        assert_eq!(
            store.get_password(legacy_host).unwrap().as_deref(),
            Some("legacy"),
            "un archivo plano debe seguir cargando con cifrado activo"
        );
        store.set_password(new_host, "nueva").unwrap();
        drop(store);

        let migrated = std::fs::read_to_string(&path).unwrap();
        assert!(migrated.contains("\"ciphertext\""), "el guardado debe migrar al sobre");
        assert!(migrated.contains("argon2id"));

        let reopened = open_encrypted(&path).unwrap();
        assert_eq!(reopened.get_password(legacy_host).unwrap().as_deref(), Some("legacy"));
        assert_eq!(reopened.get_password(new_host).unwrap().as_deref(), Some("nueva"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn envelope_never_contains_the_plaintext_password() {
        let path = temp_path("encrypted-no-plaintext");
        let _ = std::fs::remove_file(&path);
        let host = HostId::new();
        let password = "super-secret-plaintext-value";

        let store = open_encrypted(&path).unwrap();
        store.set_password(host, password).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(password), "el archivo no debe contener la contraseña en claro");
        assert!(raw.contains("\"ciphertext\""));
        assert!(raw.contains("\"salt\""));
        assert!(raw.contains("\"nonce\""));

        let envelope: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let ciphertext = BASE64.decode(envelope["ciphertext"].as_str().unwrap()).unwrap();
        assert!(
            !ciphertext.windows(password.len()).any(|window| window == password.as_bytes()),
            "ni el ciphertext debe contener el texto plano"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn wrong_passphrase_is_reported() {
        let path = temp_path("encrypted-wrong-pass");
        let _ = std::fs::remove_file(&path);
        let host = HostId::new();
        open_encrypted(&path).unwrap().set_password(host, "s3cret").unwrap();

        let wrong = SecretsEncryption::new(Zeroizing::new("otra passphrase".to_owned()));
        let result = FileSecretStore::open_with_encryption(&path, Some(wrong));
        assert!(result.is_err());
        if let Err(error) = result {
            assert!(
                error.0.contains("passphrase") || error.0.contains("descifrar"),
                "el error debe explicar el descifrado: {}",
                error.0
            );
            assert!(!error.0.contains("s3cret"), "el error no debe filtrar secretos");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn tampered_ciphertext_is_reported() {
        let path = temp_path("encrypted-tampered");
        let _ = std::fs::remove_file(&path);
        let host = HostId::new();
        open_encrypted(&path).unwrap().set_password(host, "s3cret").unwrap();

        let raw = std::fs::read_to_string(&path).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let mut ciphertext = BASE64.decode(value["ciphertext"].as_str().unwrap()).unwrap();
        ciphertext[0] ^= 0xff;
        value["ciphertext"] = serde_json::Value::String(BASE64.encode(ciphertext));
        std::fs::write(&path, serde_json::to_string(&value).unwrap()).unwrap();

        let result = open_encrypted(&path);
        assert!(result.is_err());
        if let Err(error) = result {
            assert!(
                error.0.contains("alterado") || error.0.contains("descifrar"),
                "el error debe mencionar la manipulación: {}",
                error.0
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn encrypted_file_without_encryption_enabled_is_reported() {
        let path = temp_path("encrypted-disabled");
        let _ = std::fs::remove_file(&path);
        open_encrypted(&path).unwrap().set_password(HostId::new(), "s3cret").unwrap();

        let result = FileSecretStore::open(&path);
        assert!(result.is_err());
        if let Err(error) = result {
            assert!(error.0.contains("cifrado"), "debe avisar del cifrado: {}", error.0);
            assert!(error.0.contains("secrets_encryption"));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn encrypted_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let path = temp_path("encrypted-perms");
        let _ = std::fs::remove_file(&path);
        open_encrypted(&path).unwrap().set_password(HostId::new(), "x").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn passphrase_file_is_trimmed_and_direct_value_wins() {
        let path = temp_path("passphrase-file");
        std::fs::write(&path, "  clave del archivo \n\n").unwrap();

        let from_file = resolve_passphrase(None, Some(&path)).unwrap().unwrap();
        assert_eq!(from_file.as_str(), "clave del archivo");

        let direct = resolve_passphrase(Some("desde env"), Some(&path)).unwrap().unwrap();
        assert_eq!(direct.as_str(), "desde env", "ARKA_SECRETS_PASSPHRASE gana al archivo");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn encryption_enabled_without_passphrase_fails() {
        let result = encryption_from_sources(true, None, None);
        assert!(result.is_err());
        if let Err(error) = result {
            assert!(
                error.0.contains("passphrase"),
                "el error debe nombrar la passphrase: {}",
                error.0
            );
        }
    }

    #[test]
    fn encryption_disabled_ignores_the_passphrase() {
        let result = encryption_from_sources(false, Some("ignorada"), None);
        assert!(result.unwrap().is_none());
    }

    #[derive(Clone, Default)]
    struct FakeKeyring {
        entries: Arc<Mutex<HashMap<String, String>>>,
        fail_set: bool,
        fail_get: bool,
        fail_delete: bool,
    }

    impl FakeKeyring {
        fn failing(fail_set: bool, fail_get: bool, fail_delete: bool) -> Self {
            Self { entries: Arc::default(), fail_set, fail_get, fail_delete }
        }

        fn key(service: &str, host: HostId) -> String {
            format!("{service}/{}", host)
        }

        fn insert(&self, service: &str, host: HostId, password: &str) {
            self.entries.lock().unwrap().insert(Self::key(service, host), password.to_owned());
        }

        fn contains(&self, service: &str, host: HostId) -> bool {
            self.entries.lock().unwrap().contains_key(&Self::key(service, host))
        }
    }

    impl KeyringBackend for FakeKeyring {
        fn set(&self, service: &str, user: &str, password: &str) -> Result<(), String> {
            if self.fail_set {
                return Err("keyring no disponible".to_owned());
            }
            self.entries.lock().unwrap().insert(format!("{service}/{user}"), password.to_owned());
            Ok(())
        }

        fn get(&self, service: &str, user: &str) -> Result<Option<String>, String> {
            if self.fail_get {
                return Err("keyring bloqueado".to_owned());
            }
            Ok(self.entries.lock().unwrap().get(&format!("{service}/{user}")).cloned())
        }

        fn delete(&self, service: &str, user: &str) -> Result<(), String> {
            if self.fail_delete {
                return Err("keyring bloqueado".to_owned());
            }
            self.entries.lock().unwrap().remove(&format!("{service}/{user}"));
            Ok(())
        }
    }

    fn fallback(keyring: FakeKeyring, path: &Path) -> FallbackSecretStore {
        FallbackSecretStore::new(
            Arc::new(KeyringSecretStore::new(keyring)),
            FileSecretStore::open(path).unwrap(),
        )
    }

    fn fallback_with_probe(keyring: FakeKeyring, path: &Path) -> FallbackSecretStore {
        let store = Arc::new(KeyringSecretStore::new(keyring));
        let probe_source = Arc::clone(&store);
        let keyring_probe: KeyringProbe = Arc::new(move || probe_source.probe());
        let keyring: Arc<dyn SecretStore> = store;
        FallbackSecretStore {
            keyring,
            file: FileSecretStore::open(path).unwrap(),
            keyring_probe: Some(keyring_probe),
        }
    }

    #[test]
    fn keyring_probe_succeeds_when_backend_is_reachable() {
        let store = KeyringSecretStore::new(FakeKeyring::default());
        assert!(store.probe());
    }

    #[test]
    fn keyring_probe_fails_when_backend_is_unreachable() {
        let store = KeyringSecretStore::new(FakeKeyring::failing(false, true, false));
        assert!(!store.probe());
    }

    #[test]
    fn fallback_without_probe_reports_unknown_keyring_health() {
        let path = temp_path("fallback-health-unknown");
        let _ = std::fs::remove_file(&path);
        let store = fallback(FakeKeyring::default(), &path);

        assert_eq!(store.keyring_available(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fallback_with_probe_reports_keyring_health() {
        let path = temp_path("fallback-health-known");
        let _ = std::fs::remove_file(&path);

        let healthy = fallback_with_probe(FakeKeyring::default(), &path);
        assert_eq!(healthy.keyring_available(), Some(true));

        let unhealthy = fallback_with_probe(FakeKeyring::failing(false, true, false), &path);
        assert_eq!(unhealthy.keyring_available(), Some(false));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn keyring_store_roundtrips_passwords() {
        let store = KeyringSecretStore::new(FakeKeyring::default());
        let host = HostId::new();

        store.set_password(host, "s3cret").unwrap();
        assert_eq!(store.get_password(host).unwrap().as_deref(), Some("s3cret"));
        store.delete_password(host).unwrap();
        assert_eq!(store.get_password(host).unwrap(), None);
    }

    #[test]
    fn keyring_store_treats_missing_entry_as_none() {
        let store = KeyringSecretStore::new(FakeKeyring::default());
        assert_eq!(store.get_password(HostId::new()).unwrap(), None);
    }

    #[test]
    fn keyring_errors_are_reported_without_panicking() {
        let store = KeyringSecretStore::new(FakeKeyring::failing(true, true, true));
        let host = HostId::new();

        assert!(store.set_password(host, "x").is_err());
        assert!(store.get_password(host).is_err());
        assert!(store.delete_password(host).is_err());
    }

    #[test]
    fn fallback_set_uses_keyring_when_available() {
        let path = temp_path("fallback-set-keyring");
        let _ = std::fs::remove_file(&path);
        let keyring = FakeKeyring::default();
        let store = fallback(keyring.clone(), &path);
        let host = HostId::new();

        store.set_password(host, "s3cret").unwrap();

        assert!(keyring.contains(KEYRING_SERVICE, host));
        assert_eq!(store.file.get_password(host).unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fallback_set_writes_file_when_keyring_fails() {
        let path = temp_path("fallback-set-file");
        let _ = std::fs::remove_file(&path);
        let keyring = FakeKeyring::failing(true, false, false);
        let store = fallback(keyring, &path);
        let host = HostId::new();

        store.set_password(host, "s3cret").unwrap();

        assert_eq!(store.file.get_password(host).unwrap().as_deref(), Some("s3cret"));
        assert_eq!(store.get_password(host).unwrap().as_deref(), Some("s3cret"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fallback_get_prefers_keyring() {
        let path = temp_path("fallback-get-keyring");
        let _ = std::fs::remove_file(&path);
        let keyring = FakeKeyring::default();
        let host = HostId::new();
        keyring.insert(KEYRING_SERVICE, host, "keyring-pw");
        let store = fallback(keyring, &path);
        store.file.set_password(host, "file-pw").unwrap();

        assert_eq!(store.get_password(host).unwrap().as_deref(), Some("keyring-pw"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fallback_get_reads_legacy_file_when_keyring_has_no_entry() {
        let path = temp_path("fallback-get-legacy");
        let _ = std::fs::remove_file(&path);
        let store = fallback(FakeKeyring::default(), &path);
        let host = HostId::new();
        store.file.set_password(host, "legacy").unwrap();

        assert_eq!(store.get_password(host).unwrap().as_deref(), Some("legacy"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fallback_get_reads_file_when_keyring_fails() {
        let path = temp_path("fallback-get-error");
        let _ = std::fs::remove_file(&path);
        let store = fallback(FakeKeyring::failing(false, true, false), &path);
        let host = HostId::new();
        store.file.set_password(host, "legacy").unwrap();

        assert_eq!(store.get_password(host).unwrap().as_deref(), Some("legacy"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fallback_delete_clears_both_stores() {
        let path = temp_path("fallback-delete-both");
        let _ = std::fs::remove_file(&path);
        let keyring = FakeKeyring::default();
        let host = HostId::new();
        keyring.insert(KEYRING_SERVICE, host, "keyring-pw");
        let store = fallback(keyring.clone(), &path);
        store.file.set_password(host, "file-pw").unwrap();

        store.delete_password(host).unwrap();

        assert!(!keyring.contains(KEYRING_SERVICE, host));
        assert_eq!(store.file.get_password(host).unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fallback_delete_tolerates_keyring_failure() {
        let path = temp_path("fallback-delete-error");
        let _ = std::fs::remove_file(&path);
        let store = fallback(FakeKeyring::failing(false, false, true), &path);
        let host = HostId::new();
        store.file.set_password(host, "file-pw").unwrap();

        store.delete_password(host).unwrap();

        assert_eq!(store.file.get_password(host).unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }
}
