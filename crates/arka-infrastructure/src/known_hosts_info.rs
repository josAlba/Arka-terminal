//! Read-only view of the host keys recorded in the local `known_hosts` file.
//!
//! The inspector only reads public material: the key algorithm and its
//! SHA-256 fingerprint. It never opens a network connection and never learns
//! or replaces keys (that stays in the SSH transport, ARK-204).

use std::path::PathBuf;

use arka_application::{KnownHostKeyView, KnownHostsError, KnownHostsInspector};
use arka_domain::Host;
use russh::keys::{known_hosts::known_host_keys_path, HashAlg};

/// Default `known_hosts` location: `$HOME/.ssh/known_hosts`.
fn default_known_hosts_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ssh").join("known_hosts"))
}

/// Reads the keys recorded for a host from a `known_hosts` file.
///
/// `path == None` means `HOME` is not set: there is nothing to inspect, so the
/// adapter reports an empty list instead of failing the editor.
#[derive(Debug, Clone)]
pub struct FileKnownHostsInspector {
    path: Option<PathBuf>,
}

impl Default for FileKnownHostsInspector {
    fn default() -> Self {
        Self::new()
    }
}

impl FileKnownHostsInspector {
    /// Uses the default `$HOME/.ssh/known_hosts`.
    #[must_use]
    pub fn new() -> Self {
        Self { path: default_known_hosts_path() }
    }

    /// Uses an explicit file. Tests inject a temporary `known_hosts`.
    #[must_use]
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self { path: Some(path.into()) }
    }
}

impl KnownHostsInspector for FileKnownHostsInspector {
    fn inspect(&self, host: &Host) -> Result<Vec<KnownHostKeyView>, KnownHostsError> {
        let Some(path) = self.path.as_deref() else {
            // No `HOME`: there cannot be a user `known_hosts` to inspect.
            return Ok(Vec::new());
        };
        // The helper returns an empty list when the file is missing or cannot
        // be opened, which matches "no key recorded" for the editor.
        let keys = known_host_keys_path(host.hostname(), host.port(), path).map_err(|error| {
            KnownHostsError::new(format!("no se pudo leer {}: {error}", path.display()))
        })?;
        Ok(keys
            .into_iter()
            .map(|(_, key)| KnownHostKeyView {
                algorithm: key.algorithm().to_string(),
                fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    use arka_domain::{AuthMethod, HostId, NewHost};
    use chrono::Utc;
    use russh::keys::{known_hosts::learn_known_hosts_path, PublicKey};

    use super::*;

    // Public fixtures: two ed25519 host keys. No private material is handled.
    const KEY_A: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ";
    const KEY_B: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIA6rWI3G2sz07DnfFlrouTcysQlj2P+jpNSOEWD9OJ3X";

    fn test_key(base64: &str) -> PublicKey {
        russh::keys::parse_public_key_base64(base64).expect("fixture must be a valid public key")
    }

    fn test_host(hostname: &str, port: u16) -> Host {
        Host::create(
            HostId::new(),
            NewHost {
                name: "Servidor de pruebas".to_string(),
                hostname: hostname.to_string(),
                port: Some(port),
                username: "deploy".to_string(),
                auth: AuthMethod::Agent,
                tags: vec![],
                group: None,
                jump_host_id: None,
                shell_enabled: true,
            },
            Utc::now(),
        )
        .expect("valid host fixture")
    }

    /// Temporary directory removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let unique = format!(
                "arka-known-hosts-{tag}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or_default()
            );
            let path = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn known_hosts(&self) -> PathBuf {
            self.0.join("known_hosts")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn recorded(dir: &Path, host: &str, port: u16, key: &PublicKey) {
        learn_known_hosts_path(host, port, key, dir).expect("learn key into fixture");
    }

    #[test]
    fn one_recorded_key_is_reported_with_algorithm_and_sha256_fingerprint() {
        let dir = TempDir::new("one");
        let path = dir.known_hosts();
        let key = test_key(KEY_A);
        recorded(&path, "example.com", 2222, &key);

        let keys = FileKnownHostsInspector::with_path(&path)
            .inspect(&test_host("example.com", 2222))
            .expect("inspect known hosts");

        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].algorithm, key.algorithm().to_string());
        assert_eq!(keys[0].fingerprint, key.fingerprint(HashAlg::Sha256).to_string());
        assert!(
            keys[0].fingerprint.starts_with("SHA256:"),
            "falta el prefijo: {}",
            keys[0].fingerprint
        );
    }

    #[test]
    fn multiple_keys_for_the_same_host_are_all_reported() {
        let dir = TempDir::new("multiple");
        let path = dir.known_hosts();
        let first = test_key(KEY_A);
        let second = test_key(KEY_B);
        recorded(&path, "example.com", 2222, &first);
        recorded(&path, "example.com", 2222, &second);

        let keys = FileKnownHostsInspector::with_path(&path)
            .inspect(&test_host("example.com", 2222))
            .expect("inspect known hosts");

        assert_eq!(keys.len(), 2, "se esperaban las dos claves: {keys:?}");
        let fingerprints: Vec<_> = keys.iter().map(|key| key.fingerprint.as_str()).collect();
        assert!(fingerprints.contains(&first.fingerprint(HashAlg::Sha256).to_string().as_str()));
        assert!(fingerprints.contains(&second.fingerprint(HashAlg::Sha256).to_string().as_str()));
    }

    #[test]
    fn keys_for_another_host_are_not_reported() {
        let dir = TempDir::new("other");
        let path = dir.known_hosts();
        recorded(&path, "other.example.com", 22, &test_key(KEY_A));

        let keys = FileKnownHostsInspector::with_path(&path)
            .inspect(&test_host("example.com", 2222))
            .expect("inspect known hosts");

        assert!(keys.is_empty(), "no debe mezclar hosts: {keys:?}");
    }

    #[test]
    fn empty_file_yields_no_keys() {
        let dir = TempDir::new("empty");
        let path = dir.known_hosts();
        std::fs::write(&path, "").expect("write empty known_hosts");

        let keys = FileKnownHostsInspector::with_path(&path)
            .inspect(&test_host("example.com", 22))
            .expect("inspect known hosts");

        assert!(keys.is_empty());
    }

    #[test]
    fn missing_file_yields_no_keys() {
        let dir = TempDir::new("missing");
        let path = dir.known_hosts();

        let keys = FileKnownHostsInspector::with_path(&path)
            .inspect(&test_host("example.com", 22))
            .expect("a missing file is not an error");

        assert!(keys.is_empty());
    }

    #[test]
    fn read_errors_are_reported_in_spanish() {
        let dir = TempDir::new("invalid-utf8");
        let path = dir.known_hosts();
        std::fs::write(&path, [0xff, 0xfe, 0xfd]).expect("write invalid utf-8");

        let error = FileKnownHostsInspector::with_path(&path)
            .inspect(&test_host("example.com", 22))
            .expect_err("invalid utf-8 must fail");

        assert!(error.to_string().contains("no se pudo leer"), "mensaje inesperado: {error}");
        assert!(
            error.to_string().contains(&path.display().to_string()),
            "el error debe nombrar el archivo: {error}"
        );
    }
}
