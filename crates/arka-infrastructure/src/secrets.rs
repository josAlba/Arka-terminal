use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

use arka_application::{SecretError, SecretStore};
use arka_domain::HostId;

/// JSON file secret store, created with `0600` permissions on Unix.
///
/// This is intentionally the smallest useful implementation for the MVP.
/// The backlog tracks moving to the OS keyring / encrypted storage.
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
}
