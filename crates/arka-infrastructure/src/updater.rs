//! Signed update manifests (ARK-804).
//!
//! Arka never installs anything behind the user's back. With
//! `update_manifest_url` and `update_public_key` configured it can fetch a
//! signed manifest, verify the Ed25519 signature and download an artifact whose
//! SHA-256 matches. The downloaded file is left in the data directory for the
//! user (or a package manager) to install.
//!
//! Manifest shape (the signature covers the canonical JSON of all fields except
//! `signature`):
//!
//! ```json
//! {
//!   "version": "0.2.0",
//!   "notes": "…",
//!   "artifacts": [
//!     { "target": "linux-x86_64", "url": "https://…", "sha256": "…" }
//!   ],
//!   "signature": "base64…"
//! }
//! ```

use std::{io::Read, path::PathBuf, time::Duration};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Largest manifest accepted from the network.
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
/// Largest update artifact accepted from the network.
pub const MAX_ARTIFACT_BYTES: u64 = 100 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// One downloadable artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateArtifact {
    pub target: String,
    pub url: String,
    pub sha256: String,
}

/// Signed update manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub artifacts: Vec<UpdateArtifact>,
    #[serde(default)]
    pub signature: String,
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheck {
    /// The manifest is valid but not newer than the running build.
    UpToDate { version: String },
    /// A newer version with an artifact for this target.
    Available { manifest: UpdateManifest, artifact: UpdateArtifact },
    /// A newer version exists but has no artifact for this platform.
    NoArtifactForTarget { version: String },
}

/// Errors while checking or downloading an update.
#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("la actualización no está configurada (falta URL o clave pública)")]
    NotConfigured,
    #[error("clave pública de actualizaciones inválida: {0}")]
    InvalidKey(String),
    #[error("no se pudo descargar el manifiesto: {0}")]
    Fetch(String),
    #[error("el manifiesto de actualización no es válido: {0}")]
    InvalidManifest(String),
    #[error("la firma del manifiesto no es válida")]
    InvalidSignature,
    #[error("el artefacto no coincide con el SHA-256 publicado")]
    ChecksumMismatch,
    #[error("el artefacto supera el límite de {MAX_ARTIFACT_BYTES} bytes")]
    ArtifactTooLarge,
}

/// Parses a manifest from JSON bytes.
pub fn parse_manifest(bytes: &[u8]) -> Result<UpdateManifest, UpdateError> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(UpdateError::InvalidManifest(
            "el manifiesto supera el tamaño máximo".to_owned(),
        ));
    }
    serde_json::from_slice(bytes).map_err(|error| UpdateError::InvalidManifest(error.to_string()))
}

/// Serializes the manifest without its signature, in a stable shape.
#[must_use]
pub fn manifest_payload(manifest: &UpdateManifest) -> Vec<u8> {
    #[derive(Serialize)]
    struct Payload<'a> {
        version: &'a str,
        notes: &'a str,
        artifacts: &'a [UpdateArtifact],
    }
    serde_json::to_vec(&Payload {
        version: &manifest.version,
        notes: &manifest.notes,
        artifacts: &manifest.artifacts,
    })
    .unwrap_or_default()
}

/// Verifies the Ed25519 signature over [`manifest_payload`].
pub fn verify_manifest(
    manifest: &UpdateManifest,
    public_key_base64: &str,
) -> Result<(), UpdateError> {
    let key_bytes = BASE64
        .decode(public_key_base64.trim())
        .map_err(|error| UpdateError::InvalidKey(error.to_string()))?;
    let key_bytes: [u8; 32] = key_bytes
        .try_into()
        .map_err(|_| UpdateError::InvalidKey("la clave debe tener 32 bytes".to_owned()))?;
    let key = VerifyingKey::from_bytes(&key_bytes)
        .map_err(|error| UpdateError::InvalidKey(error.to_string()))?;
    let signature_bytes = BASE64
        .decode(manifest.signature.trim())
        .map_err(|error| UpdateError::InvalidManifest(error.to_string()))?;
    let signature = Signature::from_slice(&signature_bytes)
        .map_err(|error| UpdateError::InvalidManifest(error.to_string()))?;
    key.verify_strict(&manifest_payload(manifest), &signature)
        .map_err(|_| UpdateError::InvalidSignature)
}

/// Returns `target` in the `os-arch` shape used by manifests.
#[must_use]
pub fn current_target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Compares dotted numeric versions, ignoring build metadata and prerelease.
#[must_use]
pub fn is_newer(candidate: &str, current: &str) -> bool {
    fn parts(value: &str) -> Vec<u64> {
        value
            .split(['-', '+'])
            .next()
            .unwrap_or(value)
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    }
    let candidate = parts(candidate);
    let current = parts(current);
    for index in 0..candidate.len().max(current.len()) {
        let left = candidate.get(index).copied().unwrap_or(0);
        let right = current.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    false
}

/// Picks the artifact for `target`, if any.
#[must_use]
pub fn artifact_for<'a>(manifest: &'a UpdateManifest, target: &str) -> Option<&'a UpdateArtifact> {
    manifest.artifacts.iter().find(|artifact| artifact.target == target)
}

/// Evaluates a parsed manifest against the running version.
#[must_use]
pub fn evaluate(manifest: UpdateManifest, current_version: &str, target: &str) -> UpdateCheck {
    if !is_newer(&manifest.version, current_version) {
        return UpdateCheck::UpToDate { version: manifest.version };
    }
    let artifact = artifact_for(&manifest, target).cloned();
    match artifact {
        Some(artifact) => UpdateCheck::Available { manifest, artifact },
        None => UpdateCheck::NoArtifactForTarget { version: manifest.version },
    }
}

/// Fetches, verifies and evaluates the remote manifest.
pub fn check_for_update(
    url: &str,
    public_key_base64: &str,
    current_version: &str,
    target: &str,
) -> Result<UpdateCheck, UpdateError> {
    if url.trim().is_empty() || public_key_base64.trim().is_empty() {
        return Err(UpdateError::NotConfigured);
    }
    let bytes = fetch_limited(url, MAX_MANIFEST_BYTES)?;
    let manifest = parse_manifest(&bytes)?;
    verify_manifest(&manifest, public_key_base64)?;
    Ok(evaluate(manifest, current_version, target))
}

/// Downloads an artifact, verifies its SHA-256 and stores it in `dir`.
pub fn download_artifact(
    artifact: &UpdateArtifact,
    dir: &std::path::Path,
) -> Result<PathBuf, UpdateError> {
    let bytes = fetch_limited(&artifact.url, MAX_ARTIFACT_BYTES)?;
    let digest = Sha256::digest(&bytes);
    let expected = artifact.sha256.trim().to_ascii_lowercase();
    if format!("{digest:x}") != expected {
        return Err(UpdateError::ChecksumMismatch);
    }
    std::fs::create_dir_all(dir).map_err(|error| {
        UpdateError::Fetch(format!("no se pudo crear {}: {error}", dir.display()))
    })?;
    let name =
        artifact.url.rsplit('/').next().filter(|name| !name.is_empty()).unwrap_or("arka-update");
    let path = dir.join(name);
    let temporary = path.with_extension("download");
    std::fs::write(&temporary, &bytes)
        .map_err(|error| UpdateError::Fetch(format!("no se pudo escribir: {error}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temporary, &path)
        .map_err(|error| UpdateError::Fetch(format!("no se pudo guardar: {error}")))?;
    Ok(path)
}

fn fetch_limited(url: &str, limit: u64) -> Result<Vec<u8>, UpdateError> {
    let agent: ureq::Agent =
        ureq::Agent::config_builder().timeout_global(Some(FETCH_TIMEOUT)).build().into();
    let mut response =
        agent.get(url).call().map_err(|error| UpdateError::Fetch(error.to_string()))?;
    if let Some(length) = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        if length > limit {
            return Err(UpdateError::ArtifactTooLarge);
        }
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| UpdateError::Fetch(error.to_string()))?;
    if bytes.len() as u64 > limit {
        return Err(UpdateError::ArtifactTooLarge);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer, SigningKey};

    use super::*;

    fn signed_manifest(version: &str, target: &str) -> (UpdateManifest, String) {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let mut manifest = UpdateManifest {
            version: version.to_owned(),
            notes: "notas".to_owned(),
            artifacts: vec![UpdateArtifact {
                target: target.to_owned(),
                url: "https://example.com/arka".to_owned(),
                sha256: "00".repeat(32),
            }],
            signature: String::new(),
        };
        let signature = key.sign(&manifest_payload(&manifest));
        manifest.signature = BASE64.encode(signature.to_bytes());
        (manifest, BASE64.encode(key.verifying_key().to_bytes()))
    }

    #[test]
    fn verifies_a_signed_manifest_and_rejects_tampering() {
        let (manifest, key) = signed_manifest("1.2.0", "linux-x86_64");
        assert!(verify_manifest(&manifest, &key).is_ok());

        let mut tampered = manifest.clone();
        tampered.version = "9.9.9".into();
        assert!(matches!(verify_manifest(&tampered, &key), Err(UpdateError::InvalidSignature)));
    }

    #[test]
    fn evaluates_newer_versions_and_targets() {
        let (manifest, _) = signed_manifest("1.2.0", "linux-x86_64");
        assert!(matches!(
            evaluate(manifest.clone(), "1.1.0", "linux-x86_64"),
            UpdateCheck::Available { .. }
        ));
        assert!(matches!(
            evaluate(manifest.clone(), "1.2.0", "linux-x86_64"),
            UpdateCheck::UpToDate { .. }
        ));
        assert!(matches!(
            evaluate(manifest.clone(), "1.0.0", "windows-x86_64"),
            UpdateCheck::NoArtifactForTarget { .. }
        ));
    }

    #[test]
    fn version_comparison_is_numeric_and_ignores_suffixes() {
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(!is_newer("1.0.0", "1.0"));
        assert!(is_newer("1.0.1-rc.1", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0"));
    }

    #[test]
    fn invalid_keys_and_manifests_are_rejected() {
        let (manifest, _) = signed_manifest("1.0.0", "linux-x86_64");
        assert!(matches!(verify_manifest(&manifest, "no-base64"), Err(UpdateError::InvalidKey(_))));
        assert!(parse_manifest(b"no json").is_err());
        let (mut unsigned, _) = signed_manifest("1.0.0", "linux-x86_64");
        unsigned.signature.clear();
        let (_, key) = signed_manifest("1.0.0", "linux-x86_64");
        assert!(verify_manifest(&unsigned, &key).is_err());
    }

    #[test]
    fn current_target_has_two_parts() {
        let target = current_target();
        assert_eq!(target.split('-').count(), 2, "target: {target}");
    }
}
