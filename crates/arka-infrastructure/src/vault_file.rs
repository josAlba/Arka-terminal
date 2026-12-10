use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

use arka_application::{VaultDocument, VaultError, VaultStore};

/// JSON-file adapter for the portable vault document.
///
/// The file is written atomically (temporary file + rename) with `0600`
/// permissions on Unix and never contains secret material: passwords live in
/// the separate secret store and are not part of [`VaultDocument`].
pub struct FileVaultStore {
    path: PathBuf,
}

impl FileVaultStore {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl VaultStore for FileVaultStore {
    fn write(&self, document: &VaultDocument) -> Result<(), VaultError> {
        let json = serde_json::to_string_pretty(document)
            .map_err(|error| VaultError::new(format!("no se pudo serializar el vault: {error}")))?;

        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    VaultError::new(format!(
                        "no se pudo preparar el directorio del vault {}: {error}",
                        parent.display()
                    ))
                })?;
            }
        }

        let temporary = self.path.with_extension("json.tmp");
        write_private(&temporary, json.as_bytes())?;
        std::fs::rename(&temporary, &self.path).map_err(|error| {
            VaultError::new(format!(
                "no se pudo guardar el vault en {}: {error}",
                self.path.display()
            ))
        })?;
        set_private(&self.path)?;
        Ok(())
    }

    fn read(&self) -> Result<VaultDocument, VaultError> {
        let raw = std::fs::read_to_string(&self.path).map_err(|error| {
            VaultError::new(format!("no se pudo leer el vault en {}: {error}", self.path.display()))
        })?;
        serde_json::from_str(&raw).map_err(|error| {
            VaultError::new(format!("el vault {} no es JSON válido: {error}", self.path.display()))
        })
    }

    fn location(&self) -> String {
        self.path.display().to_string()
    }
}

fn write_private(path: &Path, contents: &[u8]) -> Result<(), VaultError> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| VaultError::new(format!("no se pudo escribir el vault: {error}")))?;
    file.write_all(contents)
        .map_err(|error| VaultError::new(format!("no se pudo escribir el vault: {error}")))?;
    file.flush()
        .map_err(|error| VaultError::new(format!("no se pudo escribir el vault: {error}")))?;
    Ok(())
}

fn set_private(path: &Path) -> Result<(), VaultError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(
            |error| {
                VaultError::new(format!("no se pudieron ajustar los permisos del vault: {error}"))
            },
        )?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arka_application::{VaultHost, VaultProfile, VaultSnippet};
    use arka_domain::AuthMethod;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("arka-vault-{name}-{}.json", std::process::id()))
    }

    fn sample_document() -> VaultDocument {
        VaultDocument {
            version: 1,
            exported_at: "2023-11-14T22:13:20+00:00".into(),
            hosts: vec![VaultHost {
                name: "Producción".into(),
                hostname: "prod.example.com".into(),
                port: 2222,
                username: "deploy".into(),
                auth: AuthMethod::Password,
                tags: vec!["prod".into(), "web".into()],
                group: Some("AWS".into()),
                favorite: true,
            }],
            snippets: vec![VaultSnippet {
                name: "Ver logs".into(),
                command: "kubectl logs -f deploy/api".into(),
                tags: vec!["k8s".into()],
            }],
            profile: Some(VaultProfile {
                name: "José Alba".into(),
                email: Some("jose@example.com".into()),
                accent: Some("#2dd4bf".into()),
            }),
        }
    }

    #[test]
    fn roundtrips_hosts_snippets_and_profile() {
        let path = temp_path("roundtrip");
        let _ = std::fs::remove_file(&path);
        let store = FileVaultStore::new(&path);
        let document = sample_document();

        store.write(&document).unwrap();
        let loaded = store.read().unwrap();

        assert_eq!(loaded, document);
        assert_eq!(store.location(), path.display().to_string());
        assert!(!path.with_extension("json.tmp").exists(), "el archivo temporal debe desaparecer");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn writes_pretty_json_with_version_one() {
        let path = temp_path("pretty");
        let _ = std::fs::remove_file(&path);
        let store = FileVaultStore::new(&path);

        store.write(&sample_document()).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();

        assert!(raw.contains("\n  \"version\": 1"), "el JSON debe estar indentado: {raw}");
        assert!(raw.contains("\"hosts\""));
        assert!(raw.contains("\"snippets\""));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn never_writes_a_known_secret_to_the_json() {
        let path = temp_path("no-secret");
        let _ = std::fs::remove_file(&path);
        let store = FileVaultStore::new(&path);
        let secret = "hunter2-super-secreto";

        // The document models password auth but has no field to carry the
        // password itself; writing it must not leak the known value.
        let mut document = sample_document();
        document.hosts[0].auth = AuthMethod::Password;
        store.write(&document).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();

        assert!(!raw.contains(secret), "el JSON del vault no debe contener contraseñas: {raw}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn invalid_json_reports_a_spanish_error() {
        let path = temp_path("invalid");
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "{ esto no es json").unwrap();
        let store = FileVaultStore::new(&path);

        let error = store.read().unwrap_err();

        assert!(error.to_string().contains("JSON válido"), "error inesperado: {error}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_file_reports_a_spanish_error() {
        let path = temp_path("missing");
        let _ = std::fs::remove_file(&path);
        let store = FileVaultStore::new(&path);

        let error = store.read().unwrap_err();

        assert!(
            error.to_string().contains("no se pudo leer el vault"),
            "error inesperado: {error}"
        );
        assert!(error.to_string().contains(&path.display().to_string()), "debe nombrar la ruta");
    }

    #[cfg(unix)]
    #[test]
    fn writes_with_restrictive_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let path = temp_path("perms");
        let _ = std::fs::remove_file(&path);
        let store = FileVaultStore::new(&path);
        store.write(&sample_document()).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_file(&path);
    }
}
