use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use arka_application::{SecretError, SecretStore};
use arka_domain::HostId;

/// Service name under which Arka stores host passwords in the OS keyring.
const KEYRING_SERVICE: &str = "arka-terminal";

/// JSON file secret store, created with `0600` permissions on Unix.
///
/// Still used directly for existing installations and as the fallback of
/// [`FallbackSecretStore`] when the OS keyring is unavailable.
pub struct FileSecretStore {
    path: PathBuf,
    cache: Mutex<HashMap<HostId, String>>,
}

impl FileSecretStore {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, SecretError> {
        let path = path.into();
        let cache = load(&path)?;
        Ok(Self { path, cache: Mutex::new(cache) })
    }

    fn persist(&self, cache: &HashMap<HostId, String>) -> Result<(), SecretError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| SecretError::new(error.to_string()))?;
        }
        let serialized: HashMap<String, String> =
            cache.iter().map(|(id, password)| (id.to_string(), password.clone())).collect();
        let json = serde_json::to_string_pretty(&serialized)
            .map_err(|error| SecretError::new(error.to_string()))?;

        let temporary = self.path.with_extension("json.tmp");
        write_private(&temporary, json.as_bytes())?;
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
        cache.insert(host, password.to_owned());
        self.persist(&cache)
    }

    fn get_password(&self, host: HostId) -> Result<Option<String>, SecretError> {
        let cache =
            self.cache.lock().map_err(|_| SecretError::new("almacén de secretos bloqueado"))?;
        Ok(cache.get(&host).cloned())
    }

    fn delete_password(&self, host: HostId) -> Result<(), SecretError> {
        let mut cache =
            self.cache.lock().map_err(|_| SecretError::new("almacén de secretos bloqueado"))?;
        cache.remove(&host);
        self.persist(&cache)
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
pub(crate) fn fallback_store(path: impl Into<PathBuf>) -> Result<FallbackSecretStore, SecretError> {
    let file = FileSecretStore::open(path)?;
    let keyring = Arc::new(KeyringSecretStore::new(SystemKeyring));
    let probe_source = Arc::clone(&keyring);
    let keyring_probe: KeyringProbe = Arc::new(move || probe_source.probe());
    let keyring: Arc<dyn SecretStore> = keyring;
    Ok(FallbackSecretStore { keyring, file, keyring_probe: Some(keyring_probe) })
}

fn load(path: &Path) -> Result<HashMap<HostId, String>, SecretError> {
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let raw = std::fs::read_to_string(path).map_err(|error| SecretError::new(error.to_string()))?;
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    let parsed: HashMap<String, String> =
        serde_json::from_str(&raw).map_err(|error| SecretError::new(error.to_string()))?;
    let mut cache = HashMap::with_capacity(parsed.len());
    for (id, password) in parsed {
        let id = id.parse::<HostId>().map_err(|error| SecretError::new(error.to_string()))?;
        cache.insert(id, password);
    }
    Ok(cache)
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
