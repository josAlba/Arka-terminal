use std::path::{Path, PathBuf};

use directories::ProjectDirs;

/// Per-user data directory without consulting `config.json`.
///
/// [`data_dir`] applies the configuration overrides on top of this base.
#[must_use]
pub fn default_data_dir() -> PathBuf {
    ProjectDirs::from("dev", "arka", "Arka")
        .map(|dirs| dirs.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".arka"))
}

/// Root data directory, resolved from the environment, `config.json` and the
/// built-in default (in that order of precedence).
///
/// `ARKA_DATA_DIR` still overrides everything (handy for tests and portable
/// installs), followed by the `data_dir` field, portable mode and finally the
/// per-user directory.
#[must_use]
pub fn data_dir() -> PathBuf {
    crate::config::resolve().data_dir
}

#[must_use]
pub fn database_path() -> PathBuf {
    data_dir().join("arka.db")
}

#[must_use]
pub fn secrets_path() -> PathBuf {
    data_dir().join("secrets.json")
}

/// Creates the data directory with restrictive permissions on Unix.
pub fn ensure_data_dir() -> std::io::Result<PathBuf> {
    ensure_data_dir_at(&data_dir())
}

/// Creates `dir` (and its parents) with `0700` permissions on Unix.
pub fn ensure_data_dir_at(dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir.to_path_buf())
}
